// run-tests.js runs this suite with --disallow-code-generation-from-strings, as a host with eval
// disabled would: the runtime's own JavaScript layers and WinRT constructors must still work.
let refused = false;
try { new Function('return 1'); } catch (e) { refused = e instanceof EvalError; }

const ns = require('../index.js');
const { Windows, interop, win32 } = require('../nswinrt.js');
ns.installGlobals();

let pass = 0, fail = 0;
function check(name, got, expected) {
  const ok = typeof expected === 'function' ? expected(got) : Object.is(got, expected);
  if (ok) pass++;
  else { console.log(`FAIL ${name}: got ${String(got)}, expected ${String(expected)}`); fail++; }
}

check('Function constructor refused', refused, true);
check('interop layer', typeof interop.uuid, 'function');
check('items source layer', typeof globalThis.NSWinRT.makeItemsSource, 'function');
check('asDelegate layer', typeof globalThis.NSWinRT.asDelegate, 'function');

const { JsonObject, JsonValue } = Windows.Data.Json;
const obj = new JsonObject();
obj.SetNamedValue('k', JsonValue.CreateStringValue('v'));
check('WinRT constructor', obj.Stringify(), '{"k":"v"}');

const kernel32 = win32.define('kernel32.dll', { GetCurrentProcessId: { args: [], ret: 'u32' } });
check('win32 call', kernel32.GetCurrentProcessId(), process.pid);

console.log(`\n${pass} passed, ${fail} failed`);
process.exit(fail ? 1 : 0);
