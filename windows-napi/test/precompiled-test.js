// An embedder's lookup (value::set_precompiled) is asked for each function the runtime would compile:
// what it returns runs in place of compiling, and None compiles from source as before.
const ns = require('../index.js');

let pass = 0, fail = 0;
function check(name, got, expected) {
  const ok = typeof expected === 'function' ? expected(got) : Object.is(got, expected);
  if (ok) pass++;
  else { console.log(`FAIL ${name}: got ${String(got)}, expected ${String(expected)}`); fail++; }
}

check('lookup registered', ns.usePrecompiledFunctions(), true);
check('lookup registered once', ns.usePrecompiledFunctions(), false);

const { Windows, win32 } = require('../nswinrt.js');
ns.installGlobals();

const installed = ns.precompiledSources();
check('installed layers asked for', installed.length, (n) => n >= 4);
check('each source is a function expression',
  installed.every((s) => /^\(function anonymous\([\w,]*\n\) \{\n[\s\S]*\n\}\)$/.test(s)), true);
check('each source evaluates to a function', installed.every((s) => typeof (0, eval)(s) === 'function'), true);
check('each installed layer ran from the lookup', globalThis.__precompiledCalls, installed.length);
check('interop layer', typeof globalThis.NSWinRT.interop.uuid, 'function');
check('items source layer', typeof globalThis.NSWinRT.makeItemsSource, 'function');
check('asDelegate layer', typeof globalThis.NSWinRT.asDelegate, 'function');

const kernel32 = win32.define('kernel32.dll', { GetCurrentProcessId: { args: [], ret: 'u32' } });
check('win32 call', kernel32.GetCurrentProcessId(), process.pid);

const asked = ns.precompiledSources().length;
const { JsonObject, JsonValue } = Windows.Data.Json;
const obj = new JsonObject();
obj.SetNamedValue('k', JsonValue.CreateStringValue('v'));
check('WinRT constructor from the lookup', obj.Stringify(), '{"k":"v"}');
check('class factory asked for',
  ns.precompiledSources().slice(asked).some((s) => s.startsWith('(function anonymous(native,sharedProto,clsName,sealed\n')), true);

ns.answerPrecompiled(false);
const calls = globalThis.__precompiledCalls;
const askedBefore = ns.precompiledSources().length;
const { Uri } = Windows.Foundation;
check('WinRT constructor compiled from source', new Uri('https://example.com/a').Host, 'example.com');
check('lookup asked first', ns.precompiledSources().length, (n) => n > askedBefore);
check('no lookup function ran', globalThis.__precompiledCalls, calls);

console.log(`\n${pass} passed, ${fail} failed`);
process.exit(fail ? 1 : 0);
