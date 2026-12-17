// Runtime builtin modules (`ns:module`, `ns:runtime`, `ns:util`, `node:module`, `node:url`,
// `node:util`) and the shared `inspect`/`format` console formatter, per the iOS runtime's
// docs/ns-builtin-modules.md. Evaluated once per realm by every engine: the classic runtime's
// HELPER_SOURCE and the napi engines' prelude both include this file. Engine-conservative (ES5
// syntax) so QuickJS, Hermes, V8 and JSC all run it unchanged.
(function (g) {
  'use strict';
  if (typeof g.__nsRequireBuiltin === 'function') { return; }

  var ObjectProto = Object.prototype;
  var hasOwn = Function.prototype.call.bind(ObjectProto.hasOwnProperty);
  var objectToString = Function.prototype.call.bind(ObjectProto.toString);
  var isEnumerable = Function.prototype.call.bind(ObjectProto.propertyIsEnumerable);
  var functionToString = Function.prototype.call.bind(Function.prototype.toString);
  var getOwnDescriptor = Object.getOwnPropertyDescriptor;
  var getOwnSymbols = Object.getOwnPropertySymbols || function () { return []; };
  var getProto = Object.getPrototypeOf;
  var objectKeys = Object.keys;
  var freeze = Object.freeze;
  var isArray = Array.isArray;
  var jsonStringify = JSON.stringify;
  var StringCtor = String;
  var TypeErrorCtor = TypeError;
  var ErrorCtor = Error;
  var PromiseCtor = Promise;

  function getter(proto, name) {
    var d = proto && getOwnDescriptor(proto, name);
    return d && d.get ? Function.prototype.call.bind(d.get) : null;
  }
  var mapSize = getter(Map.prototype, 'size');
  var setSize = getter(Set.prototype, 'size');
  var typedArrayLength = typeof Uint8Array === 'function' ? getter(getProto(Uint8Array.prototype), 'length') : null;
  var arrayBufferByteLength = typeof ArrayBuffer === 'function' ? getter(ArrayBuffer.prototype, 'byteLength') : null;
  var dataViewByteLength = typeof DataView === 'function' ? getter(DataView.prototype, 'byteLength') : null;
  var isView = typeof ArrayBuffer === 'function' && ArrayBuffer.isView ? ArrayBuffer.isView : function () { return false; };

  function hidden(name, value) {
    Object.defineProperty(g, name, { value: value, writable: false, enumerable: false, configurable: true });
  }

  // inspect: depth-limited, output-capped, cycle-safe, never invokes getters (except a guarded
  // `error.stack` read and custom toString overrides).

  var DEFAULT_DEPTH = 2;
  var MAX_ENTRIES = 100;
  var MAX_STRING = 10000;
  var MAX_TOTAL = 16384;
  var BUDGET_EXHAUSTED = { budget: true };
  var IDENT = /^[A-Za-z_$][A-Za-z0-9_$]*$/;

  function inspect(value, options) {
    var ctx = {
      depth: options && typeof options.depth === 'number' ? options.depth : DEFAULT_DEPTH,
      remaining: MAX_TOTAL,
      ancestors: new Set(),
      truncated: false,
      out: undefined
    };
    var result;
    try {
      result = formatValue(ctx, value, 0);
    } catch (e) {
      if (e === BUDGET_EXHAUSTED) {
        ctx.truncated = true;
        result = ctx.out !== undefined ? ctx.out : '';
      } else {
        try { result = '[inspect failed: ' + safeString(e) + ']'; } catch (ignored) { result = '[inspect failed]'; }
      }
    }
    return ctx.truncated ? result + '... (output truncated)' : result;
  }

  function spend(ctx, text) {
    ctx.remaining -= text.length;
    if (ctx.remaining < 0) {
      ctx.out = text.slice(0, text.length + ctx.remaining);
      throw BUDGET_EXHAUSTED;
    }
    return text;
  }

  function safeString(value) {
    try { return StringCtor(value); } catch (ignored) { return '?'; }
  }

  function quoteString(str) {
    var clipped = str;
    var suffix = '';
    if (clipped.length > MAX_STRING) {
      clipped = clipped.slice(0, MAX_STRING);
      suffix = '... ' + (str.length - MAX_STRING) + ' more characters';
    }
    var quoted;
    try { quoted = jsonStringify(clipped); } catch (ignored) { quoted = "'" + clipped + "'"; }
    return quoted + suffix;
  }

  function brandName(brand) {
    return brand.slice(8, -1);
  }

  // WinRT proxies and other native-backed objects: a short tag instead of a walk into the graph.
  function nativeHint(value) {
    var describe = g.__nsDescribeNative;
    if (typeof describe !== 'function') { return undefined; }
    try {
      var hint = describe(value);
      return typeof hint === 'string' && hint !== '' ? hint : undefined;
    } catch (ignored) {
      return undefined;
    }
  }

  function formatValue(ctx, value, depth) {
    if (value === null) { return 'null'; }
    var type = typeof value;
    if (type === 'undefined') { return 'undefined'; }
    if (type === 'string') { return quoteString(value); }
    if (type === 'number') { return value === 0 && 1 / value < 0 ? '-0' : StringCtor(value); }
    if (type === 'boolean') { return value ? 'true' : 'false'; }
    if (type === 'bigint') { return StringCtor(value) + 'n'; }
    if (type === 'symbol') { return safeString(value); }
    if (type === 'function') { return formatFunction(value); }

    var hint = nativeHint(value);
    if (hint !== undefined) { return '[' + hint + ']'; }
    if (ctx.ancestors.has(value)) { return '[Circular]'; }
    if (depth > ctx.depth) {
      var brand = objectToString(value);
      return brand === '[object Object]' ? '[Object]' : '[' + brandName(brand) + ']';
    }
    ctx.ancestors.add(value);
    try {
      return formatObject(ctx, value, depth);
    } finally {
      ctx.ancestors['delete'](value);
    }
  }

  function formatFunction(fn) {
    var name = '';
    var desc = getOwnDescriptor(fn, 'name');
    if (desc !== undefined && typeof desc.value === 'string') { name = desc.value; }
    var isClass = false;
    try { isClass = functionToString(fn).indexOf('class') === 0; } catch (ignored) {}
    if (isClass) { return name === '' ? '[class (anonymous)]' : '[class ' + name + ']'; }
    return name === '' ? '[Function (anonymous)]' : '[Function: ' + name + ']';
  }

  function formatObject(ctx, value, depth) {
    var brand = objectToString(value);
    if (isArray(value)) { return formatArray(ctx, value, depth); }
    if (brand === '[object Map]' && mapSize) { return formatMapLike(ctx, value, depth, true); }
    if (brand === '[object Set]' && setSize) { return formatMapLike(ctx, value, depth, false); }
    if (brand === '[object Date]') {
      var time = Date.prototype.getTime.call(value);
      return time !== time ? 'Invalid Date' : Date.prototype.toISOString.call(value);
    }
    if (brand === '[object RegExp]') { return RegExp.prototype.toString.call(value); }
    if (brand === '[object Error]') { return formatError(ctx, value); }
    if (brand === '[object Promise]') { return 'Promise {}'; }
    if (isView(value)) {
      var name = brandName(brand);
      try {
        var size = brand === '[object DataView]' ? dataViewByteLength(value) : typedArrayLength(value);
        return name + '(' + size + ')';
      } catch (ignored) {
        return name;
      }
    }
    if (brand === '[object ArrayBuffer]' || brand === '[object SharedArrayBuffer]') {
      try {
        var bytes = brand === '[object ArrayBuffer]' && arrayBufferByteLength ? arrayBufferByteLength(value) : value.byteLength;
        return brandName(brand) + '(' + bytes + ')';
      } catch (ignored) {
        return brandName(brand);
      }
    }
    var customToString = findCustomToString(value);
    if (customToString !== undefined) {
      try {
        var str = customToString.call(value);
        if (typeof str === 'string' && str !== '') {
          return spend(ctx, str.length > MAX_STRING ? str.slice(0, MAX_STRING) : str);
        }
      } catch (ignored) {}
    }
    return formatPlainObject(ctx, value, depth);
  }

  // A toString that is not Object.prototype's, as a data property up the chain.
  function findCustomToString(value) {
    var target = value;
    for (var i = 0; target !== null && target !== ObjectProto && i < 32; i++) {
      var desc = getOwnDescriptor(target, 'toString');
      if (desc !== undefined) { return typeof desc.value === 'function' ? desc.value : undefined; }
      target = getProto(target);
    }
    return undefined;
  }

  function formatError(ctx, err) {
    var messageDesc = getOwnDescriptor(err, 'message');
    var message = messageDesc !== undefined && typeof messageDesc.value === 'string' ? messageDesc.value : '';
    var name = 'Error';
    var nameDesc = getOwnDescriptor(err, 'name');
    if (nameDesc !== undefined && typeof nameDesc.value === 'string') {
      name = nameDesc.value;
    } else {
      try {
        var proto = getProto(err);
        var protoName = proto && getOwnDescriptor(proto, 'name');
        if (protoName && typeof protoName.value === 'string') { name = protoName.value; }
      } catch (ignored) {}
    }
    var header = message === '' ? name : name + ': ' + message;
    try {
      var stack = err.stack;
      if (typeof stack === 'string' && stack !== '') {
        if (typeof g.__ns_remapStack === 'function') {
          try {
            var remapped = g.__ns_remapStack(stack);
            if (typeof remapped === 'string') { stack = remapped; }
          } catch (ignored) {}
        }
        // Engines whose stack is frames only (QuickJS, Hermes) still get the message line.
        if (stack.indexOf(header) < 0) { stack = header + '\n' + stack; }
        return spend(ctx, stack);
      }
    } catch (ignored) {}
    return header;
  }

  function formatArray(ctx, arr, depth) {
    var parts = [];
    var len = arr.length;
    var shown = len > MAX_ENTRIES ? MAX_ENTRIES : len;
    var emptyRun = 0;
    for (var i = 0; i < shown; i++) {
      var desc = getOwnDescriptor(arr, i);
      if (desc === undefined) { emptyRun++; continue; }
      if (emptyRun > 0) { parts.push('<' + emptyRun + ' empty item' + (emptyRun > 1 ? 's' : '') + '>'); emptyRun = 0; }
      parts.push(formatProperty(ctx, desc, depth));
    }
    if (emptyRun > 0) { parts.push('<' + emptyRun + ' empty item' + (emptyRun > 1 ? 's' : '') + '>'); }
    if (len > shown) { parts.push('... ' + (len - shown) + ' more items'); }
    return spend(ctx, parts.length === 0 ? '[]' : '[ ' + parts.join(', ') + ' ]');
  }

  function formatMapLike(ctx, coll, depth, isMap) {
    var parts = [];
    var total = isMap ? mapSize(coll) : setSize(coll);
    var shown = total > MAX_ENTRIES ? MAX_ENTRIES : total;
    var iter = isMap ? Map.prototype.entries.call(coll) : Set.prototype.values.call(coll);
    for (var i = 0; i < shown; i++) {
      var step = iter.next();
      if (step.done) { break; }
      if (isMap) {
        parts.push(formatValue(ctx, step.value[0], depth + 1) + ' => ' + formatValue(ctx, step.value[1], depth + 1));
      } else {
        parts.push(formatValue(ctx, step.value, depth + 1));
      }
    }
    if (total > shown) { parts.push('... ' + (total - shown) + ' more items'); }
    var label = (isMap ? 'Map(' : 'Set(') + total + ')';
    return spend(ctx, parts.length === 0 ? label + ' {}' : label + ' { ' + parts.join(', ') + ' }');
  }

  function formatPlainObject(ctx, value, depth) {
    var parts = [];
    var keys = objectKeys(value);
    var shown = keys.length > MAX_ENTRIES ? MAX_ENTRIES : keys.length;
    for (var i = 0; i < shown; i++) {
      var desc = getOwnDescriptor(value, keys[i]);
      if (desc === undefined) { continue; }
      parts.push(formatKey(keys[i]) + ': ' + formatProperty(ctx, desc, depth));
    }
    if (keys.length > shown) { parts.push('... ' + (keys.length - shown) + ' more properties'); }
    var symbols = getOwnSymbols(value);
    for (var j = 0; j < symbols.length && j < MAX_ENTRIES; j++) {
      if (isEnumerable(value, symbols[j])) {
        var sdesc = getOwnDescriptor(value, symbols[j]);
        if (sdesc !== undefined) { parts.push('[' + safeString(symbols[j]) + ']: ' + formatProperty(ctx, sdesc, depth)); }
      }
    }
    var prefix = '';
    var proto = getProto(value);
    if (proto === null) {
      prefix = '[Object: null prototype] ';
    } else {
      var ctorDesc = getOwnDescriptor(proto, 'constructor');
      var ctor = ctorDesc !== undefined ? ctorDesc.value : undefined;
      if (typeof ctor === 'function') {
        var nameDesc = getOwnDescriptor(ctor, 'name');
        var name = nameDesc !== undefined ? nameDesc.value : undefined;
        if (typeof name === 'string' && name !== '' && name !== 'Object') { prefix = name + ' '; }
      }
    }
    return spend(ctx, parts.length === 0 ? prefix + '{}' : prefix + '{ ' + parts.join(', ') + ' }');
  }

  function formatProperty(ctx, desc, depth) {
    if (desc.get !== undefined) { return desc.set !== undefined ? '[Getter/Setter]' : '[Getter]'; }
    if (desc.set !== undefined) { return '[Setter]'; }
    return formatValue(ctx, desc.value, depth + 1);
  }

  function formatKey(key) {
    return IDENT.test(key) ? key : "'" + key + "'";
  }

  // format: Node-style printf (%s %d %i %f %j %o %O %%); extra arguments are appended
  // space-separated.

  function formatNumber(value) {
    return value === 0 && 1 / value < 0 ? '-0' : StringCtor(value);
  }

  function formatInteger(value, toNumber) {
    if (typeof value === 'symbol') { return 'NaN'; }
    if (typeof value === 'bigint') { return StringCtor(value) + 'n'; }
    return formatNumber(toNumber(value));
  }

  function stringify(value) {
    try { return jsonStringify(value); } catch (ignored) { return '[Circular]'; }
  }

  function toDisplayString(value) {
    return typeof value === 'string' ? value : inspect(value);
  }

  function format() {
    var args = arguments;
    var first = args[0];
    var str = '';
    var a = 0;
    var join = '';
    if (typeof first === 'string') {
      if (args.length === 1) { return first; }
      var lastPos = 0;
      for (var i = 0; i < first.length - 1; i++) {
        if (first.charCodeAt(i) !== 37) { continue; }
        var next = first.charCodeAt(++i);
        if (a + 1 === args.length) {
          if (next === 37) {
            str += first.slice(lastPos, i);
            lastPos = i + 1;
          }
          continue;
        }
        var replacement;
        switch (next) {
          case 115: // s
            replacement = toDisplayString(args[++a]);
            break;
          case 100: // d
            replacement = formatInteger(args[++a], Number);
            break;
          case 105: // i
            replacement = formatInteger(args[++a], parseInt);
            break;
          case 102: { // f
            var f = args[++a];
            replacement = typeof f === 'symbol' ? 'NaN' : formatNumber(parseFloat(f));
            break;
          }
          case 106: // j
            replacement = stringify(args[++a]);
            break;
          case 111: // o
          case 79: // O
            replacement = inspect(args[++a]);
            break;
          case 37: // %
            str += first.slice(lastPos, i);
            lastPos = i + 1;
            continue;
          default:
            continue;
        }
        if (lastPos !== i - 1) { str += first.slice(lastPos, i - 1); }
        str += replacement;
        lastPos = i + 1;
      }
      if (lastPos !== 0) {
        a++;
        join = ' ';
        if (lastPos < first.length) { str += first.slice(lastPos); }
      }
    }
    while (a < args.length) {
      str += join + toDisplayString(args[a]);
      join = ' ';
      a++;
    }
    return str;
  }

  // The builtin registry. A specifier resolves to a builtin before any file or npm lookup; each
  // module is built on first use and is a per-realm singleton.

  var factories = Object.create(null);
  var modules = Object.create(null);
  var building = Object.create(null);

  function requireBuiltin(specifier) {
    if (specifier in modules) { return modules[specifier]; }
    if (typeof specifier === 'string' && specifier.indexOf(NATIVE_PREFIX) === 0) {
      return nativeNamespaceFor(specifier, ErrorCtor);
    }
    if (!(specifier in factories)) { throw new ErrorCtor('No such built-in module: ' + specifier); }
    if (building[specifier]) { throw new ErrorCtor('Circular require of built-in module: ' + specifier); }
    building[specifier] = true;
    try {
      modules[specifier] = factories[specifier](requireBuiltin);
    } finally {
      delete building[specifier];
    }
    return modules[specifier];
  }

  function isBuiltinSpecifier(specifier) {
    return typeof specifier === 'string' && (specifier.indexOf('ns:') === 0 || specifier.indexOf('node:') === 0);
  }

  // Node's determineSpecificType, for ERR_INVALID_ARG_TYPE messages.
  function describeReceived(value) {
    if (value === null) { return 'null'; }
    if (value === undefined) { return 'undefined'; }
    var type = typeof value;
    if (type === 'function') { return 'function ' + value.name; }
    if (type === 'object') {
      var ctor;
      try { ctor = value.constructor; } catch (ignored) {}
      if (ctor && typeof ctor.name === 'string' && ctor.name !== '') { return 'an instance of ' + ctor.name; }
      return inspect(value, { depth: -1 });
    }
    if (type === 'string') {
      var shown = value.length > 28 ? value.slice(0, 25) + '...' : value;
      return shown.indexOf("'") < 0 ? "type string ('" + shown + "')" : 'type string (' + jsonStringify(shown) + ')';
    }
    if (type === 'number') { return 'type number (' + formatNumber(value) + ')'; }
    if (type === 'bigint') { return 'type bigint (' + StringCtor(value) + 'n)'; }
    return 'type ' + type + ' (' + safeString(value) + ')';
  }

  function invalidRequireId(value) {
    return new TypeErrorCtor('The "id" argument must be of type string. Received ' + describeReceived(value));
  }

  var CREATE_REQUIRE_ERROR = "The argument 'filename' must be a file URL object, file URL string, or absolute path string.";

  function appDir() {
    return (g.__nsAppRoot || '').replace(/[\\\/]+$/, '') + '\\app';
  }

  function isAbsolutePath(value) {
    return /^[A-Za-z]:[\\\/]/.test(value) || /^[\\\/]/.test(value);
  }

  // A `file:` URL string to the path it names; `/C:/x` becomes `C:\x`.
  function fileUrlToPathForRequire(href) {
    var rest = href.slice('file://'.length);
    var authorityEnd = rest.indexOf('/');
    if (authorityEnd < 0) { throw new TypeErrorCtor(CREATE_REQUIRE_ERROR); }
    var authority = rest.slice(0, authorityEnd);
    if (authority !== '' && authority.toLowerCase() !== 'localhost') { throw new TypeErrorCtor(CREATE_REQUIRE_ERROR); }
    rest = rest.slice(authorityEnd).replace(/[?#].*$/, '');
    try { rest = decodeURIComponent(rest); } catch (ignored) { throw new TypeErrorCtor(CREATE_REQUIRE_ERROR); }
    return /^\/[A-Za-z]:/.test(rest) ? rest.slice(1).replace(/\//g, '\\') : rest;
  }

  function urlStringToPath(value) {
    if (value.indexOf('file://') === 0) { return fileUrlToPathForRequire(value); }
    if (value.indexOf('http://') === 0 || value.indexOf('https://') === 0) {
      throw new TypeErrorCtor('createRequire() cannot take an http(s) URL (' + value + '): require() of a dev-served module is not supported. Pass an app-root file path and use import() for remote modules.');
    }
    // `app:///x` is the app folder's `x`, the same file as `~/x`.
    if (value.indexOf('app:') === 0) {
      var rest = value.slice(4).replace(/[?#].*$/, '').replace(/^\/+/, '');
      try { rest = decodeURIComponent(rest); } catch (ignored) { throw new TypeErrorCtor(CREATE_REQUIRE_ERROR); }
      return appDir() + '\\' + rest.replace(/\//g, '\\');
    }
    throw new TypeErrorCtor(CREATE_REQUIRE_ERROR);
  }

  // The file a minted require resolves relative to; a trailing separator names the directory.
  function requireBaseFile(filenameOrURL) {
    var filepath;
    if (typeof filenameOrURL === 'object' && filenameOrURL !== null) {
      var href = filenameOrURL.href;
      if (typeof href !== 'string') { throw new TypeErrorCtor(CREATE_REQUIRE_ERROR); }
      filepath = urlStringToPath(href);
    } else if (typeof filenameOrURL !== 'string') {
      throw new TypeErrorCtor(CREATE_REQUIRE_ERROR);
    } else if (isAbsolutePath(filenameOrURL)) {
      filepath = filenameOrURL;
    } else {
      filepath = urlStringToPath(filenameOrURL);
    }
    return /[\\\/]$/.test(filepath) ? filepath + 'noop.js' : filepath;
  }

  function mintRequire(base, pumping) {
    var makeRequire = g.__nsMakeRequire;
    if (typeof makeRequire !== 'function') { throw new ErrorCtor('require is not available in this runtime'); }
    return makeRequire(base, pumping);
  }

  function createRequire(filenameOrURL, options) {
    if (options !== undefined) { throw new TypeErrorCtor('options are not supported on createRequire'); }
    return mintRequire(requireBaseFile(filenameOrURL), null);
  }

  var PUMPING_OPTIONS = ['deadlineSeconds', 'onTimeout', 'pumpRunLoop'];

  function validatePumpingOptions(options) {
    var resolved = { deadlineSeconds: 60, throwOnTimeout: true, pumpRunLoop: false };
    if (options === undefined) { return resolved; }
    if (typeof options !== 'object' || options === null) {
      throw new TypeErrorCtor('createPumpingRequire: options must be an object');
    }
    var keys = objectKeys(options);
    for (var i = 0; i < keys.length; i++) {
      if (PUMPING_OPTIONS.indexOf(keys[i]) < 0) {
        throw new TypeErrorCtor("createPumpingRequire: unknown option '" + keys[i] + "'");
      }
    }
    var deadline = options.deadlineSeconds;
    if (deadline !== undefined) {
      if (typeof deadline !== 'number' || !isFinite(deadline) || deadline <= 0) {
        throw new TypeErrorCtor("createPumpingRequire: 'deadlineSeconds' must be a positive finite number");
      }
      resolved.deadlineSeconds = deadline;
    }
    var onTimeout = options.onTimeout;
    if (onTimeout !== undefined) {
      if (onTimeout !== 'throw' && onTimeout !== 'return-pending') {
        throw new TypeErrorCtor("createPumpingRequire: 'onTimeout' must be 'throw' or 'return-pending'");
      }
      resolved.throwOnTimeout = onTimeout === 'throw';
    }
    var pumpRunLoop = options.pumpRunLoop;
    if (pumpRunLoop !== undefined) {
      if (typeof pumpRunLoop !== 'boolean') {
        throw new TypeErrorCtor("createPumpingRequire: 'pumpRunLoop' must be a boolean");
      }
      resolved.pumpRunLoop = pumpRunLoop;
    }
    return freeze(resolved);
  }

  function createPumpingRequire(filenameOrURL, options) {
    var pumping = validatePumpingOptions(options);
    return mintRequire(requireBaseFile(filenameOrURL), pumping);
  }

  // require() of an ES module (`.mjs`): Node's require(esm) rule, plus the pumping variant.

  // The graph's namespace once it has evaluated synchronously, its evaluation promise while it
  // settles, or 'async' (linked, not evaluated) for a top-level-await graph unless `allowAsync`.
  function loadForRequire(path, allowAsync) {
    var runner = g.__nsEsmRunner;
    if (runner && typeof runner.requireModule === 'function') { return runner.requireModule(path, allowAsync); }
    if (typeof g.__nsEsmRequire !== 'function') { throw new ErrorCtor('require() of ES modules is not available in this runtime'); }
    return g.__nsEsmRequire(path, allowAsync);
  }

  function evictModule(path) {
    var runner = g.__nsEsmRunner;
    if (runner && typeof runner.evict === 'function') { runner.evict(path); }
    else if (typeof g.__nsEsmEvict === 'function') { g.__nsEsmEvict(path); }
  }

  function pendingNamespace(path) {
    var runner = g.__nsEsmRunner;
    if (runner && typeof runner.namespaceOf === 'function') { return runner.namespaceOf(path); }
    return typeof g.__nsEsmNamespace === 'function' ? g.__nsEsmNamespace(path) : undefined;
  }

  function runLoopTurn(pumpTasks, pumpRunLoop) {
    if (typeof g.__nsRunLoopTurn === 'function') { g.__nsRunLoopTurn(pumpTasks, pumpRunLoop); }
  }

  // A microtask checkpoint is ignored while one is already running, so a probe that doesn't run
  // means this call is itself inside a microtask.
  function insideMicrotask() {
    var ran = false;
    Promise.resolve().then(function () { ran = true; });
    runLoopTurn(false, false);
    return !ran;
  }

  var facades = typeof WeakMap === 'function' ? new WeakMap() : null;

  // Node's populateCJSExportsFromESM cascade.
  function cjsExportsOf(ns) {
    if (hasOwn(ns, 'module.exports')) { return ns['module.exports']; }
    if (!hasOwn(ns, 'default') || hasOwn(ns, '__esModule')) { return ns; }
    var cached = facades && facades.get(ns);
    if (cached) { return cached; }
    var facade = Object.create(null);
    var names = objectKeys(ns);
    for (var i = 0; i < names.length; i++) {
      (function (name) {
        Object.defineProperty(facade, name, { enumerable: true, get: function () { return ns[name]; } });
      })(names[i]);
    }
    Object.defineProperty(facade, '__esModule', { enumerable: true, value: true });
    if (typeof Symbol === 'function' && Symbol.toStringTag) {
      Object.defineProperty(facade, Symbol.toStringTag, { value: 'Module' });
    }
    freeze(facade);
    if (facades) { facades.set(ns, facade); }
    return facade;
  }

  function asyncGraphRefusal(path) {
    return new ErrorCtor("require() cannot load ES module '" + path + "': the module graph contains top-level await. Use import() or createPumpingRequire from ns:module instead.");
  }

  function microtaskRefusal(path) {
    return new ErrorCtor("createPumpingRequire cannot settle module graph '" + path + "' from inside a microtask (after an await or inside a promise callback): the event loop cannot be pumped re-entrantly. Call it from a task context, or use import().");
  }

  // Set by the JavaScriptCore host, whose microtasks only drain when the outermost call returns.
  function microtasksDrainOnReturn() {
    return g.__nsMicrotasksDrainOnReturn === true;
  }

  function jscRefusal(path) {
    return new ErrorCtor("createPumpingRequire cannot settle module graph '" + path + "' on JavaScriptCore: its microtask queue only drains when the outermost call returns, so the graph cannot be pumped in place. Use import() instead.");
  }

  function requireEsm(path, pumping) {
    var result = loadForRequire(path, false);
    if (result === 'async') {
      if (!pumping) { throw asyncGraphRefusal(path); }
      if (microtasksDrainOnReturn()) { throw jscRefusal(path); }
      if (insideMicrotask()) { throw microtaskRefusal(path); }
      result = loadForRequire(path, true);
    }
    if (result instanceof PromiseCtor) {
      if (!pumping) { throw asyncGraphRefusal(path); }
      var state = { done: false, failed: false, value: undefined };
      result.then(function () {
        state.done = true;
      }, function (e) {
        state.done = true;
        state.failed = true;
        state.value = e;
      });
      runLoopTurn(false, false);
      if (!state.done && microtasksDrainOnReturn()) { throw jscRefusal(path); }
      if (!state.done && insideMicrotask()) { throw microtaskRefusal(path); }
      var end = Date.now() + pumping.deadlineSeconds * 1000;
      while (!state.done && Date.now() < end) { runLoopTurn(true, pumping.pumpRunLoop); }
      if (!state.done) {
        if (pumping.throwOnTimeout) {
          evictModule(path);
          throw new ErrorCtor('Top-level await timed out for ES module ' + path);
        }
        return pendingNamespace(path);
      }
      if (state.failed) { throw state.value; }
      result = pendingNamespace(path);
    }
    return cjsExportsOf(result);
  }

  // JSON-safe copy of a configureLoader config: undefined top-level sections are absent; any other
  // value JSON can't carry becomes null, so validation reports it instead of dropping it.
  function configJson(config) {
    return jsonStringify(config, function (key, value) {
      if (value === undefined && this === config) { return undefined; }
      var type = typeof value;
      if (value === undefined || type === 'function' || type === 'symbol' || type === 'bigint') { return null; }
      return value;
    });
  }

  function configureLoader(config) {
    if (config === null || typeof config !== 'object') {
      throw new TypeErrorCtor('configureLoader expects a config object');
    }
    try {
      g.__nsModuleConfigureLoader(configJson(config));
    } catch (e) {
      if (e instanceof TypeErrorCtor) { throw e; }
      throw new TypeErrorCtor(e && e.message ? e.message : StringCtor(e));
    }
  }

  function invalidateModules(urls) {
    if (!isArray(urls)) { throw new TypeErrorCtor('invalidateModules expects an array of URL strings'); }
    for (var i = 0; i < urls.length; i++) {
      if (typeof urls[i] !== 'string') { throw new TypeErrorCtor('invalidateModules: urls[' + i + '] must be a string'); }
    }
    return g.__nsModuleInvalidate(urls);
  }

  factories['ns:module'] = function () {
    return freeze({
      configureLoader: configureLoader,
      invalidateModules: invalidateModules,
      getLoadedModuleUrls: function getLoadedModuleUrls() {
        return g.__nsModuleLoadedUrls();
      },
      createRequire: createRequire,
      createPumpingRequire: createPumpingRequire,
      // Windows keeps no HTTP module cache (every fetch is no-cache), so these only validate.
      setHttpCacheEnabled: function setHttpCacheEnabled(enabled) {
        if (typeof enabled !== 'boolean') { throw new TypeErrorCtor('setHttpCacheEnabled expects a boolean'); }
      },
      clearHttpCache: function clearHttpCache() {},
      setDevBootComplete: function setDevBootComplete(done) {
        if (typeof g.__nsModuleSetDevBootComplete === 'function') { g.__nsModuleSetDevBootComplete(!!done); }
      }
    });
  };
  // Only engines with a module loader provide the natives.
  if (typeof g.__nsModuleConfigureLoader !== 'function') { delete factories['ns:module']; }

  factories['ns:runtime'] = function () {
    return freeze({
      setConfig: function setConfig(key, value) {
        if (arguments.length < 2 || typeof key !== 'string') { throw new TypeErrorCtor('setConfig expects (key: string, value)'); }
        var error = g.__nsRuntimeSetConfig(key, value);
        if (typeof error === 'string') { throw new TypeErrorCtor(error); }
      },
      getConfig: function getConfig(key) {
        if (arguments.length < 1 || typeof key !== 'string') { throw new TypeErrorCtor('getConfig expects (key: string)'); }
        var value = g.__nsRuntimeGetConfig(key);
        if (typeof value !== 'string') { throw new TypeErrorCtor("Unknown runtime config key: '" + key + "'"); }
        return value;
      }
    });
  };

  factories['ns:util'] = function () {
    return freeze({ inspect: inspect, format: format, TextEncoder: g.TextEncoder, TextDecoder: g.TextDecoder });
  };

  // ns:inspector loads on first use, but its intrinsics are taken now, before
  // app code could patch them.

  var inspectorIntrinsics = {
    Error: Error, Map: Map, Set: Set, String: String, TypeError: TypeError,
    ArrayIsArray: Array.isArray,
    JSONStringify: JSON.stringify,
    NumberIsInteger: Number.isInteger,
    ObjectDefineProperty: Object.defineProperty,
    ObjectFreeze: Object.freeze,
    PromiseResolve: Promise.resolve.bind(Promise),
    SymbolDispose: typeof Symbol === 'function' ? Symbol.dispose : undefined
  };
  var inspectorMethods = {
    ArrayPrototypeIndexOf: Array.prototype.indexOf,
    ArrayPrototypePush: Array.prototype.push,
    ArrayPrototypeSlice: Array.prototype.slice,
    ArrayPrototypeSplice: Array.prototype.splice,
    FunctionPrototypeApply: Function.prototype.apply,
    FunctionPrototypeCall: Function.prototype.call,
    MapPrototypeDelete: Map.prototype['delete'],
    MapPrototypeGet: Map.prototype.get,
    MapPrototypeSet: Map.prototype.set,
    PromisePrototypeThen: Promise.prototype.then,
    RegExpPrototypeTest: RegExp.prototype.test,
    SetIteratorPrototypeNext: getProto(new Set().values()).next,
    SetPrototypeAdd: Set.prototype.add,
    SetPrototypeDelete: Set.prototype['delete'],
    SetPrototypeHas: Set.prototype.has,
    SetPrototypeValues: Set.prototype.values,
    StringPrototypeIndexOf: String.prototype.indexOf,
    StringPrototypeSlice: String.prototype.slice
  };
  var uncurryThis = Function.prototype.bind.bind(Function.prototype.call);
  var inspectorNative = g.__nsInspectorModule;
  var inspectorBinding = g.__nsInspectorBinding;
  var dateNow = Date.now;
  var ENGINE_DOMAINS = ['Runtime', 'Debugger', 'Profiler', 'HeapProfiler', 'Console', 'Schema'];

  factories['ns:inspector'] = function () {
    var primordials = {};
    var name;
    for (name in inspectorIntrinsics) { primordials[name] = inspectorIntrinsics[name]; }
    for (name in inspectorMethods) { primordials[name] = uncurryThis(inspectorMethods[name]); }
    function none() {}
    function unavailable() { throw new ErrorCtor('The inspector is not available'); }
    var binding = {
      available: false,
      attach: unavailable,
      passOn: none,
      addSubtype: function () { return 0; },
      removeSubtype: none,
      connections: function () { return []; },
      send: none,
      wrapObject: unavailable,
      unwrapObject: unavailable,
      releaseObjectGroup: unavailable,
      addInspectedObject: unavailable,
      captureStackTrace: none,
      checkDomain: function (domain) {
        if (ENGINE_DOMAINS.indexOf(domain) !== -1) {
          throw new ErrorCtor('The ' + domain + ' domain is implemented by the runtime');
        }
      },
      monotonicTime: function () {
        var performance = g.performance;
        return (performance && typeof performance.now === 'function' ? performance.now() : dateNow()) / 1000;
      },
      wallTime: function () { return dateNow() / 1000; },
      logError: function (text) {
        if (g.console && typeof g.console.error === 'function') { g.console.error('ns:inspector: ' + text); }
      }
    };
    var native = typeof inspectorBinding === 'function' ? inspectorBinding() : undefined;
    for (name in native) { binding[name] = native[name]; }
    var exports = {};
    inspectorNative()(exports, binding, freeze(primordials));
    return exports;
  };
  if (typeof inspectorNative !== 'function') { delete factories['ns:inspector']; }

  // ns:interop (rfcs#56): the members this runtime supports. A member a platform lacks is absent.

  if (!g.__nsInitializer) {
    Object.defineProperty(g, '__nsInitializer', {
      value: freeze({ args: Symbol('interop.initializer.args'), native: Symbol('interop.initializer.native') })
    });
  }
  var initializer = g.__nsInitializer;

  factories['ns:interop'] = function () {
    var exports = { initializer: initializer };
    if (typeof g.NativeClass === 'function') { exports.NativeClass = g.NativeClass; }
    return freeze(exports);
  };

  // ns:native (rfcs#58): WinRT namespaces as `ns:native/windows/<Namespace>`.

  var NATIVE_PREFIX = 'ns:native/';
  var NATIVE_PLATFORM = 'windows';
  var namespaceObjects = Object.create(null);

  function parseNativeSpecifier(specifier) {
    if (typeof specifier !== 'string' || specifier.indexOf(NATIVE_PREFIX) !== 0) { return null; }
    var parts = specifier.slice(NATIVE_PREFIX.length).split('/');
    if (parts.length < 2 || parts.length > 3) { return null; }
    for (var i = 0; i < parts.length; i++) {
      if (parts[i] === '') { return null; }
    }
    return { platform: parts[0], namespace: parts[1], name: parts.length === 3 ? parts[2] : undefined };
  }

  // The value of a type the namespace declares, or undefined: child namespaces, names the
  // metadata lacks or filters out, and other platforms' names are absent.
  function readNativeMember(platform, ns, name) {
    if (platform !== NATIVE_PLATFORM || typeof name !== 'string') { return undefined; }
    if (typeof g.__nsNativeKind !== 'function' || g.__nsNativeKind(ns + '.' + name) !== 'type') { return undefined; }
    try {
      var value = g;
      var segments = ns.split('.');
      for (var i = 0; i < segments.length && value != null; i++) { value = value[segments[i]]; }
      return value == null ? undefined : value[name];
    } catch (ignored) {
      return undefined;
    }
  }

  function nativeNamespace(platform, ns) {
    var key = platform + '/' + ns;
    if (key in namespaceObjects) { return namespaceObjects[key]; }
    var target = {};
    var view = new Proxy(target, {
      get: function (t, name) {
        var bound = t[name];
        if (bound !== undefined || name in ObjectProto) { return bound; }
        var value = readNativeMember(platform, ns, name);
        if (value !== undefined) {
          Object.defineProperty(t, name, { value: value, writable: false, enumerable: false, configurable: false });
        }
        return value;
      },
      has: function (t, name) {
        if (hasOwn(t, name) || name in ObjectProto) { return true; }
        return readNativeMember(platform, ns, name) !== undefined;
      },
      getOwnPropertyDescriptor: function (t, name) {
        if (!hasOwn(t, name)) {
          var value = readNativeMember(platform, ns, name);
          if (value === undefined) { return undefined; }
          Object.defineProperty(t, name, { value: value, writable: false, enumerable: false, configurable: false });
        }
        return getOwnDescriptor(t, name);
      },
      set: function () { return false; },
      defineProperty: function () { return false; },
      deleteProperty: function (t, name) { return !(hasOwn(t, name) || readNativeMember(platform, ns, name) !== undefined); },
      setPrototypeOf: function () { return false; },
      preventExtensions: function () {
        throw new TypeErrorCtor('A native namespace object cannot be made non-extensible: ' + NATIVE_PREFIX + key);
      }
    });
    namespaceObjects[key] = view;
    return view;
  }

  function invalidNativeSpecifier(specifier, Ctor) {
    return new Ctor("Invalid native namespace specifier '" + specifier +
      "': expected 'ns:native/<platform>/<namespace>' or 'ns:native/<platform>/<namespace>/<Name>'.");
  }

  function nativeNamespaceFor(specifier, Ctor) {
    var parsed = parseNativeSpecifier(specifier);
    if (!parsed || parsed.name !== undefined) { throw invalidNativeSpecifier(specifier, Ctor); }
    return nativeNamespace(parsed.platform, parsed.namespace);
  }

  function resolveNativeSymbol(specifier) {
    var parsed = parseNativeSpecifier(specifier);
    if (!parsed || parsed.name === undefined) { throw invalidNativeSpecifier(specifier, TypeErrorCtor); }
    return { parsed: parsed, value: readNativeMember(parsed.platform, parsed.namespace, parsed.name) };
  }

  factories['ns:native'] = function () {
    return freeze({
      namespace: function namespace(specifier) { return nativeNamespaceFor(specifier, TypeErrorCtor); },
      resolve: function resolve(specifier) {
        var r = resolveNativeSymbol(specifier);
        if (r.value === undefined) {
          throw new ErrorCtor(r.parsed.platform !== NATIVE_PLATFORM
            ? "'" + specifier + "' names another platform's namespace; this runtime is '" + NATIVE_PLATFORM + "'."
            : "'" + r.parsed.namespace + "' does not export '" + r.parsed.name + "' in this app's metadata.");
        }
        return r.value;
      },
      tryResolve: function tryResolve(specifier) { return resolveNativeSymbol(specifier).value; }
    });
  };

  // node: shims, each a distinct frozen object over the ns: module it adapts.

  factories['node:module'] = function () {
    return freeze({ createRequire: createRequire });
  };

  factories['node:util'] = function (require) {
    var util = require('ns:util');
    return freeze({ inspect: util.inspect, format: util.format, TextEncoder: util.TextEncoder, TextDecoder: util.TextDecoder });
  };

  factories['node:url'] = function () {
    var INVALID_ARG = 'The "path" argument must be of type string or an instance of URL.';
    var HEX = '0123456789ABCDEF';

    function toUrl(input) {
      var href;
      if (typeof input === 'string') {
        href = input;
      } else if (input !== null && typeof input === 'object' && typeof input.href === 'string') {
        href = input.href;
      } else {
        throw new TypeErrorCtor(INVALID_ARG);
      }
      try {
        return new g.URL(href);
      } catch (ignored) {
        throw new TypeErrorCtor(INVALID_ARG);
      }
    }

    // Node's win32 rules: a drive letter is required, and the path uses backslashes.
    function fileURLToPath(input) {
      var url = toUrl(input);
      if (url.protocol !== 'file:') { throw new TypeErrorCtor('The URL must be of scheme file'); }
      var host = url.hostname;
      if (host !== '' && host.toLowerCase() !== 'localhost') {
        throw new TypeErrorCtor('File URL host must be "localhost" or empty');
      }
      var pathname = url.pathname;
      for (var i = 0; i < pathname.length; i++) {
        if (pathname.charAt(i) !== '%') { continue; }
        var third = pathname.charCodeAt(i + 2) | 0x20;
        if (pathname.charAt(i + 1) === '2' && third === 102) {
          throw new TypeErrorCtor('File URL path must not include encoded / characters');
        }
        if (pathname.charAt(i + 1) === '5' && third === 99) {
          throw new TypeErrorCtor('File URL path must not include encoded \\ or / characters');
        }
      }
      pathname = decodeURIComponent(pathname.replace(/\//g, '\\'));
      var letter = pathname.charCodeAt(1) | 0x20;
      if (letter < 97 || letter > 122 || pathname.charAt(2) !== ':') {
        throw new TypeErrorCtor('File URL path must be absolute');
      }
      return pathname.slice(1);
    }

    function encodePathChars(filepath) {
      var encoded = '';
      for (var i = 0; i < filepath.length; i++) {
        var ch = filepath.charAt(i);
        var code = filepath.charCodeAt(i);
        if (code < 0x21 || code === 0x7f || ch === '%' || ch === '?' || ch === '#' || ch === '"' ||
            ch === '<' || ch === '>' || ch === '`' || ch === '{' || ch === '}') {
          encoded += '%' + HEX.charAt((code >> 4) & 0xf) + HEX.charAt(code & 0xf);
        } else {
          encoded += ch;
        }
      }
      return encoded;
    }

    function pathToFileURL(filepath) {
      if (typeof filepath !== 'string') { throw new TypeErrorCtor('The "path" argument must be of type string.'); }
      var p = filepath;
      if (/^\\\\\?\\/.test(p)) { p = /^\\\\\?\\UNC\\/i.test(p) ? '\\\\' + p.slice(8) : p.slice(4); }
      var drive = /^[A-Za-z]:[\\\/]/.test(p);
      var unc = /^[\\\/]{2}[^\\\/]/.test(p);
      if (!drive && !unc && !/^[\\\/]/.test(p)) {
        throw new TypeErrorCtor('The "path" argument must be an absolute path.');
      }
      p = p.replace(/\\/g, '/');
      if (unc) {
        var rest = p.slice(2);
        var slash = rest.indexOf('/');
        var host = slash < 0 ? rest : rest.slice(0, slash);
        return new g.URL('file://' + host + encodePathChars(slash < 0 ? '/' : rest.slice(slash)));
      }
      return new g.URL((drive ? 'file:///' : 'file://') + encodePathChars(p));
    }

    return freeze({ fileURLToPath: fileURLToPath, pathToFileURL: pathToFileURL });
  };

  hidden('__nsRequireBuiltin', requireBuiltin);
  hidden('__nsIsBuiltinSpecifier', isBuiltinSpecifier);
  hidden('__nsInvalidRequireId', invalidRequireId);
  hidden('__nsRequireEsm', requireEsm);
  hidden('__nsFormat', format);
  hidden('__inspect', inspect);
})(globalThis);
