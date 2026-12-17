// ns:inspector without a frontend, on every engine:
//   nativescript-windows packages/test/esm/inspector.mjs
// Prints one line per check, then `inspector: ok` or `inspector: FAILED`.
import { createRequire } from 'node:module';
import * as namespace from 'ns:inspector';
import inspector from 'ns:inspector';

const require = createRequire(import.meta.url);
let failures = 0;
const eq = (actual, expected, name) => {
  const [a, e] = [JSON.stringify(actual), JSON.stringify(expected)];
  if (a !== e) failures++;
  console.log(`inspector: ${name} ${a === e ? 'ok' : `FAILED (got ${a}, expected ${e})`}`);
};
const errorOf = (f) => { try { f(); } catch (e) { return `${e.constructor.name}: ${e.message}`; } return 'no error'; };
const errorName = (f) => { try { f(); } catch (e) { return e.constructor.name; } return 'no error'; };
const { provide, handle, on, emit, isEnabled, sessions, subtype, ProtocolError, monotonicTime, wallTime, captureStackTrace } = inspector;

eq([require('ns:inspector') === inspector, (await import('ns:inspector')).default === inspector, namespace.provide === provide],
  [true, true, true], 'one module object via import, require and import()');
eq([Object.isFrozen(inspector), Object.keys(inspector).sort()],
  [true, ['ProtocolError', 'captureStackTrace', 'emit', 'handle', 'isEnabled', 'monotonicTime', 'on', 'provide', 'sessions', 'subtype', 'wallTime']],
  'frozen, with exactly the declared surface');

eq([
  () => provide('lowercase'), () => provide('Two words'), () => provide('Valid', 5), () => provide('Valid', { alwaysEnabled: 'yes' }),
  () => handle('Valid', () => {}), () => handle('valid.command', () => {}), () => handle('Valid.command'),
  () => handle('Valid.command', () => {}, { order: 'first' }), () => on('open', () => {}), () => on('enable', () => {}),
  () => on('close'), () => isEnabled('Valid', {}), () => sessions('lowercase'),
].map(errorName), new Array(13).fill('TypeError'), 'names, functions and options are validated');

eq([undefined, null, 1, 'proto'].map((p) => errorName(() => subtype(p, 'node'))), new Array(4).fill('TypeError'), 'subtype needs a prototype object');
eq(['array', 'Node', undefined].map((n) => errorName(() => subtype({}, n))), new Array(3).fill('TypeError'), 'subtype names');
eq([errorName(() => subtype({}, 'node', 5)), errorName(() => subtype({}, 'node', { describe: 'Label' }))], ['TypeError', 'TypeError'], 'subtype options');
const marked = subtype(function View() {}.prototype, 'node', { describe: () => 'View' });
eq([Object.isFrozen(marked), typeof marked.dispose, typeof Symbol.dispose !== 'symbol' || marked[Symbol.dispose] === marked.dispose], [true, 'function', true], 'subtype returns a disposable');
marked.dispose();
marked.dispose();

for (const name of ['Runtime', 'Debugger', 'Profiler', 'HeapProfiler', 'Console', 'Schema']) {
  eq([errorOf(() => provide(name)), errorOf(() => handle(`${name}.anything`, () => {})), errorOf(() => on('enable', name, () => {}))],
    new Array(3).fill(`Error: The ${name} domain is implemented by the runtime`), `${name} is the engine's`);
}
eq([errorOf(() => handle('Tests.enable', () => {})), errorOf(() => handle('Network.loadNetworkResource', () => {}))],
  ["Error: Tests.enable is answered by the runtime; use provide() and on('enable')", 'Error: Network.loadNetworkResource is answered by the runtime'],
  'commands the runtime answers');

const first = provide('Shared');
const second = provide('Shared');
eq(errorOf(() => provide('Shared', { alwaysEnabled: true })), 'Error: The Shared domain is already provided with enable and disable', 'providers agree on alwaysEnabled');
first.dispose();
first.dispose();
eq(errorName(() => provide('Shared', { alwaysEnabled: true })), 'Error', 'a provider is still left');
second.dispose();
provide('Shared', { alwaysEnabled: true }).dispose();

const quiet = provide('Quiet');
eq([isEnabled('Quiet'), sessions('Quiet'), sessions()], [false, [], []], 'not enabled without a frontend');
emit('Quiet.event', { a: 1 });
emit('Quiet.event');
emit('Quiet.event', () => { throw new Error('never called'); });
eq([errorName(() => emit(5)), errorName(() => emit('event', {})), ...[null, 1, 'x', []].map((p) => errorName(() => emit('Quiet.event', p)))],
  new Array(6).fill('TypeError'), 'emit validates without a frontend');
quiet.dispose();

const error = new ProtocolError(-32602, 'bad params');
eq([error instanceof Error, error.name, error.code, error.message, errorName(() => new ProtocolError('x', 'y'))],
  [true, 'ProtocolError', -32602, 'bad params', 'TypeError'], 'ProtocolError');

const t0 = monotonicTime();
eq([typeof t0, monotonicTime() >= t0, Math.abs(wallTime() - Date.now() / 1000) < 5], ['number', true, true], 'clocks');
eq(captureStackTrace(), undefined, 'no stack trace without a frontend');

console.log(failures === 0 ? 'inspector: ok' : 'inspector: FAILED');
