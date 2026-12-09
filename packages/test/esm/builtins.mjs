// Builtin-module smoke app for the standalone hosts' script mode:
//   nativescript-windows packages/test/esm/builtins.mjs
// Checks ns:/node: builtins, createRequire, createPumpingRequire and TextEncoder/TextDecoder.
// Prints one line per check, then `builtins: ok` or `builtins: FAILED`.
import { createRequire as __nsCreateRequire } from "node:module";const require = __nsCreateRequire("app:///");
import nodeModule from 'node:module';
import util, { inspect, format } from 'ns:util';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { setConfig, getConfig } from 'ns:runtime';
import { createPumpingRequire, configureLoader, setHttpCacheEnabled } from 'ns:module';

var failures = 0;
function check(name, actual, expected) {
  var ok = actual === expected;
  if (!ok) { failures++; }
  console.log('builtins: ' + name + ' ' + (ok ? 'ok' : 'FAILED (got ' + String(actual) + ', expected ' + String(expected) + ')'));
}
function message(fn) {
  try { fn(); return 'no-throw'; } catch (e) { return e.name + ': ' + e.message; }
}

check('vite prelude require', typeof require, 'function');
check('node:module default', nodeModule.createRequire, __nsCreateRequire);
check('node:module frozen', Object.isFrozen(nodeModule), true);
check('require builtin', require('ns:util'), util);
check('node:util shares inspect', require('node:util').inspect, inspect);
check('ns:util TextDecoder', util.TextDecoder, globalThis.TextDecoder);
check('format', format('%s=%d %j', 'n', 7, { a: 1 }), 'n=7 {"a":1}');
check('inspect', inspect({ a: [1, 'x'] }), '{ a: [ 1, "x" ] }');
check('unknown builtin', message(function () { require('node:fs'); }), 'Error: No such built-in module: node:fs');
check('fileURLToPath', fileURLToPath('file:///C:/a%20b/c.js'), 'C:\\a b\\c.js');
check('pathToFileURL', pathToFileURL('C:\\a b\\c.js').href, 'file:///C:/a%20b/c.js');
check('createRequire bad arg', message(function () { __nsCreateRequire('relative.js'); }),
  "TypeError: The argument 'filename' must be a file URL object, file URL string, or absolute path string.");
check('invalid id', message(function () { require(7); }), 'TypeError: The "id" argument must be of type string. Received type number (7)');
setConfig('debug', 'esm');
check('ns:runtime debug', getConfig('debug'), 'esm');
setConfig('debug', '');
check('ns:runtime bad value', message(function () { setConfig('releasedObjectPolicy', 'x'); }),
  "TypeError: 'releasedObjectPolicy' must be 'report' or 'throw'");
check('configureLoader validation', message(function () { configureLoader({ importMap: { imports: { 'p/': 'x' } } }); }),
  "TypeError: configureLoader: imports: the target for 'p/' must end with '/' because the specifier key does");
check('setHttpCacheEnabled', message(function () { setHttpCacheEnabled(true); }), 'no-throw');

var bytes = new TextEncoder().encode('h\u20ac\ud83d\ude00');
var decoder = new TextDecoder();
check('utf-8 streaming', decoder.decode(bytes.subarray(0, 3), { stream: true }) + decoder.decode(bytes.subarray(3)), 'h\u20ac\ud83d\ude00');
check('utf-16be', new TextDecoder('utf-16be').decode(new Uint8Array([0, 0x41])), 'A');
check('bad label', message(function () { new TextDecoder('latin2'); }), 'RangeError: The encoding "latin2" is not supported');
check('fatal', message(function () { new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([0xc3])); }),
  'TypeError: The encoded data was not valid');

// JavaScriptCore refuses pumping a top-level-await graph before evaluating it.
var jsc = globalThis.__nsMicrotasksDrainOnReturn === true;
var JSC_REFUSAL = 'on JavaScriptCore: its microtask queue only drains when the outermost call returns';
var pumped = await new Promise(function (resolve) {
  setTimeout(function () {
    try { resolve(createPumpingRequire(import.meta.url)('./builtins-tla.mjs').late); }
    catch (e) { resolve(e.message); }
  }, 0);
});
if (jsc) {
  check('createPumpingRequire refused on JavaScriptCore', pumped.indexOf(JSC_REFUSAL) > 0 && !globalThis.__smokeTlaStarted, true);
} else {
  check('createPumpingRequire', pumped, 'after-timer');
}

var plain = __nsCreateRequire(import.meta.url);
check('require refuses top-level await before evaluating',
  message(function () { plain('./builtins-hang.mjs'); }).indexOf('the module graph contains top-level await') > 0 && !globalThis.__smokeTlaRan, true);
var inMicrotask = await Promise.resolve().then(function () {
  return [plain('./builtins-sync.mjs').sync,
    message(function () { createPumpingRequire(import.meta.url)('./builtins-hang.mjs'); }).indexOf(jsc ? JSC_REFUSAL : 'from inside a microtask') > 0,
    !globalThis.__smokeTlaRan].join('|');
});
check('sync graph inside a microtask', inMicrotask, 'sync-graph|true|true');
var timedOut = await new Promise(function (resolve) {
  setTimeout(function () {
    resolve(message(function () { createPumpingRequire(import.meta.url, { deadlineSeconds: 0.05 })('./builtins-hang.mjs'); }));
  }, 0);
});
check('pumping timeout', timedOut.indexOf(jsc ? JSC_REFUSAL : 'Top-level await timed out for ES module') >= 0 &&
  globalThis.__smokeTlaRan === (jsc ? undefined : 1), true);
import('./builtins-hang.mjs');
await Promise.resolve();
check('timeout evicts the module', globalThis.__smokeTlaRan, jsc ? 1 : 2);

console.log(failures === 0 ? 'builtins: ok' : 'builtins: FAILED');
