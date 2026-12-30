import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DOTNET_JS_PATH = path.join(__dirname, 'dotnet.js');
const DOTNET_JS_SOURCE = fs.readFileSync(DOTNET_JS_PATH, 'utf8');
const NSWINRT_JS_PATH = path.resolve(__dirname, '../../../windows-napi/nswinrt.js');
const NSWINRT_JS_SOURCE = fs.readFileSync(NSWINRT_JS_PATH, 'utf8');

function createHarness({ awaitHandler } = {}) {
    const awaitCalls = [];

    const sandbox = {
        console,
        __nsDotNetInvokeBin(handle, typeName, assembly, method) {
            if (method === 'GetNamespaceAssemblyMapJson') return '{}';
            if (method === 'RegisterUnhandledExceptionHandler') return null;
            if (method === '__members__') {
                return { properties: ['IsCompleted', 'Status', 'Message', 'StackTrace'], methods: ['Wait', 'ToString'] };
            }
            if (method === 'get_Message') return 'faulted in .NET';
            if (method === 'get_StackTrace') return '   at FakeService.DoAsync()';
            if (method === 'get_IsCompleted') return true;
            if (method === 'get_Status') return 5;
            if (method === 'CollectionKind') return 0;
            if (method === '__release') return null;
            return null;
        },
        __nsDotNetAwaitTask(handle, resolve, reject) {
            awaitCalls.push(handle);
            if (awaitHandler) {
                awaitHandler(handle, resolve, reject);
            } else {
                queueMicrotask(() => resolve(handle * 10));
            }
        },
    };
    sandbox.globalThis = sandbox;

    vm.runInNewContext(DOTNET_JS_SOURCE, sandbox, { filename: DOTNET_JS_PATH });
    return {
        NSWinRT: sandbox.NSWinRT,
        sandbox,
        awaitCalls,
        wrapTask(handle, typeName = 'System.Threading.Tasks.Task`1') {
            return sandbox.NSWinRT.dotnet.wrap({ __handle: handle, __type: typeName, __isTask: true });
        },
        wrapObject(handle, typeName = 'Test.PlainObject') {
            return sandbox.NSWinRT.dotnet.wrap({ __handle: handle, __type: typeName, __isTask: false });
        },
    };
}

test('resolved Task supports .then(), .catch(), .finally(), and Promise.resolve()', async () => {
    const h = createHarness({
        awaitHandler(_handle, resolve) {
            queueMicrotask(() => resolve(42));
        },
    });
    const task = h.wrapTask(101);

    assert.equal(typeof task.then, 'function');
    assert.equal(typeof task.catch, 'function');
    assert.equal(typeof task.finally, 'function');
    // Reading properties must NOT eagerly invoke __nsDotNetAwaitTask.
    assert.equal(h.awaitCalls.length, 0);

    // Function identity is stable across accesses.
    assert.equal(task.then, task.then);
    assert.equal(task.catch, task.catch);
    assert.equal(task.finally, task.finally);

    let catchRan = false;
    let finallyArgs = null;
    const value = await task
        .catch(() => {
            catchRan = true;
            return -1;
        })
        .finally((...args) => {
            finallyArgs = args;
        });

    assert.equal(value, 42);
    assert.equal(catchRan, false);
    assert.deepEqual(finallyArgs, []);
    assert.equal(await Promise.resolve(task), 42);
    assert.equal(await task, 42);
    assert.deepEqual(h.awaitCalls, [101]);
});

test('faulted Task .catch() recovers cleanly without synchronous throw', async () => {
    const h = createHarness({
        awaitHandler(_handle, _resolve, reject) {
            queueMicrotask(() => reject({ __handle: 900, __type: 'System.InvalidOperationException', __isTask: false }));
        },
    });
    const task = h.wrapTask(102);

    let caught = null;
    const recovered = await task.catch((err) => {
        caught = err;
        return 'fallback';
    });

    assert.equal(recovered, 'fallback');
    assert.equal(caught.message, 'faulted in .NET');
    assert.equal(caught.dotnetStack, '   at FakeService.DoAsync()');
    assert.equal(caught.nativeException.__handle, 900);
    assert.deepEqual(h.awaitCalls, [102]);
});

test('faulted Task .finally() runs callback and preserves original rejection', async () => {
    const h = createHarness({
        awaitHandler(_handle, _resolve, reject) {
            queueMicrotask(() => reject({ __handle: 901, __type: 'System.Exception', __isTask: false }));
        },
    });
    const task = h.wrapTask(103);

    let finallyCount = 0;
    await assert.rejects(
        () => task.finally(() => { finallyCount++; }),
        (err) => err && err.message === 'faulted in .NET',
    );
    assert.equal(finallyCount, 1);
    assert.deepEqual(h.awaitCalls, [103]);
});

test('detached .catch() and .finally() work without receiver binding', async () => {
    const h = createHarness({
        awaitHandler(_handle, resolve) {
            queueMicrotask(() => resolve('ok'));
        },
    });
    const task = h.wrapTask(104);
    const detachedCatch = task.catch;
    const detachedFinally = task.finally;

    let ran = false;
    assert.equal(await detachedCatch(() => 'nope'), 'ok');
    assert.equal(await detachedFinally(() => { ran = true; }), 'ok');
    assert.equal(ran, true);
    assert.deepEqual(h.awaitCalls, [104]);
});

test('NSWinRT.dotnet.taskToPromise memoizes the same Promise for proxies and raw handles', async () => {
    const h = createHarness({
        awaitHandler(_handle, resolve) {
            queueMicrotask(() => resolve('shared'));
        },
    });
    const task = h.wrapTask(105);

    const p1 = h.NSWinRT.dotnet.taskToPromise(task);
    const p2 = h.NSWinRT.dotnet.taskToPromise(task);
    const p3 = h.NSWinRT.dotnet.taskToPromise({ __handle: 105, __isTask: true });

    assert.equal(p1, p2);
    assert.equal(p2, p3);
    assert.equal(await task.then((v) => v + '!'), 'shared!');
    assert.deepEqual(h.awaitCalls, [105]);

    // Raw handle without live proxy is also memoized across calls.
    const raw1 = h.NSWinRT.dotnet.taskToPromise({ __handle: 401, __isTask: true });
    const raw2 = h.NSWinRT.dotnet.taskToPromise({ __handle: 401, __isTask: true });
    assert.equal(raw1, raw2);
    assert.equal(await raw1, 'shared');
    assert.deepEqual(h.awaitCalls, [105, 401]);
});

test('synchronous re-entry inside __nsDotNetAwaitTask does not attach twice', async () => {
    let taskRef = null;
    let reentrantPromise = null;
    const h = createHarness({
        awaitHandler(_handle, resolve) {
            // Re-enter taskToPromise and .catch synchronously before __nsDotNetAwaitTask returns.
            reentrantPromise = h.NSWinRT.dotnet.taskToPromise(taskRef);
            taskRef.catch(() => 'unused');
            resolve('reentrant-ok');
        },
    });
    taskRef = h.wrapTask(108);

    const p = h.NSWinRT.dotnet.taskToPromise(taskRef);
    assert.equal(p, reentrantPromise);
    assert.equal(await p, 'reentrant-ok');
    assert.deepEqual(h.awaitCalls, [108]);
});

test('already-memoized Task promise remains accessible even if __nsDotNetAwaitTask is later removed', async () => {
    const h = createHarness({
        awaitHandler(_handle, resolve) {
            queueMicrotask(() => resolve('cached-after-delete'));
        },
    });
    const task = h.wrapTask(109);
    const p = h.NSWinRT.dotnet.taskToPromise(task);
    delete h.sandbox.__nsDotNetAwaitTask;

    assert.equal(typeof task.then, 'function');
    assert.equal(typeof task.catch, 'function');
    assert.equal(typeof task.finally, 'function');
    assert.equal(await task.finally(() => {}), 'cached-after-delete');
    assert.equal(await p, 'cached-after-delete');
});

test('synchronous throw in __nsDotNetAwaitTask rejects via .catch() instead of throwing synchronously', async () => {
    const h = createHarness({
        awaitHandler() {
            throw new Error('released handle');
        },
    });
    const task = h.wrapTask(106);

    let caught = null;
    const result = await task.catch((err) => {
        caught = err;
        return 'handled';
    });
    assert.equal(result, 'handled');
    assert.equal(caught.message, 'released handle');
});

test('Task proxy preserves native .NET properties/methods and own JS catch/finally overrides', () => {
    const h = createHarness();
    const task = h.wrapTask(107);

    assert.equal(task.IsCompleted, true);
    assert.equal(task.Status, 5);
    task.catch = 'own-catch';
    task.finally = 'own-finally';
    assert.equal(task.catch, 'own-catch');
    assert.equal(task.finally, 'own-finally');
    assert.equal(h.awaitCalls.length, 0);
});

test('non-Task .NET object is not thenable and keeps plain JS catch/finally fields', async () => {
    const h = createHarness();
    const obj = h.wrapObject(201);

    assert.equal(obj.then, undefined);
    assert.equal(await Promise.resolve(obj), obj);

    obj.catch = 'plain-catch-field';
    obj.finally = 'plain-finally-field';
    assert.equal(obj.catch, 'plain-catch-field');
    assert.equal(obj.finally, 'plain-finally-field');
    assert.equal(h.awaitCalls.length, 0);
});

test('permissive Proxy cannot spoof internal task state in taskToPromise', async () => {
    const h = createHarness();
    let spoofed = false;
    const permissive = new Proxy({}, {
        get(_target, prop) {
            if (prop === 'then') return undefined;
            if (prop === '__handle' || prop === '__isTask') return undefined;
            return () => {
                spoofed = true;
                return Promise.resolve('spoofed');
            };
        },
    });

    const resolved = await h.NSWinRT.dotnet.taskToPromise(permissive);
    assert.equal(resolved, permissive);
    assert.equal(spoofed, false);
    assert.equal(h.awaitCalls.length, 0);
});

test('Promise.all and Promise.allSettled work seamlessly with Task proxies', async () => {
    const h = createHarness({
        awaitHandler(handle, resolve, reject) {
            if (handle === 301) queueMicrotask(() => resolve('first'));
            else if (handle === 302) queueMicrotask(() => resolve('second'));
            else queueMicrotask(() => reject({ __handle: 902, __type: 'System.Exception', __isTask: false }));
        },
    });
    const t1 = h.wrapTask(301);
    const t2 = h.wrapTask(302);
    const tFail = h.wrapTask(303);

    assert.deepEqual(await Promise.all([t1, t2]), ['first', 'second']);
    const settled = await Promise.allSettled([t1, tFail]);
    assert.equal(settled[0].status, 'fulfilled');
    assert.equal(settled[0].value, 'first');
    assert.equal(settled[1].status, 'rejected');
    assert.equal(settled[1].reason.message, 'faulted in .NET');
    assert.deepEqual(h.awaitCalls, [301, 302, 303]);
});

test('Task proxy returns undefined for then, catch, and finally when __nsDotNetAwaitTask is absent', () => {
    const h = createHarness();
    delete h.sandbox.__nsDotNetAwaitTask;
    const task = h.wrapTask(501);

    assert.equal(task.then, undefined);
    assert.equal(task.catch, undefined);
    assert.equal(task.finally, undefined);
    assert.equal(h.awaitCalls.length, 0);
});

test('windows-napi nswinrt.js toPromise delegates .NET Task proxies to NSWinRT.dotnet.taskToPromise', async () => {
    const h = createHarness({
        awaitHandler(_handle, resolve) {
            queueMicrotask(() => resolve('from-napi-topromise'));
        },
    });
    const task = h.wrapTask(601);

    const mod = { exports: {} };
    const napiSandbox = {
        module: mod,
        exports: mod.exports,
        console,
        setInterval,
        clearInterval,
        setImmediate,
        require(spec) {
            if (spec === './index.js') {
                return {
                    getNamespace: () => ({ Foundation: { AsyncStatus: { Started: 0, Completed: 1, Canceled: 2, Error: 3 } } }),
                    pumpMessages: () => {},
                    installInterop: () => {},
                    installDotnet: () => {},
                    installWin32: () => {},
                };
            }
            throw new Error('Unexpected require: ' + spec);
        },
        NSWinRT: h.NSWinRT,
    };
    napiSandbox.globalThis = napiSandbox;
    vm.runInNewContext(NSWINRT_JS_SOURCE, napiSandbox, { filename: NSWINRT_JS_PATH });

    const p1 = mod.exports.toPromise(task);
    const p2 = h.NSWinRT.dotnet.taskToPromise(task);
    assert.equal(p1, p2);
    assert.equal(await p1, 'from-napi-topromise');
    assert.deepEqual(h.awaitCalls, [601]);
});
