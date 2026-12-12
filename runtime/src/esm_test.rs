//! ES module loader behaviour that bundler output (Vite/rolldown's `bundle.mjs` + chunks)
//! depends on: entry lookup, app-rooted specifiers, `import.meta`, error propagation out of
//! module evaluation (which rejects a promise under top-level await instead of throwing), and
//! dynamic `import()` settling after TLA.

use std::path::PathBuf;

use crate::Runtime;

/// A fresh temp dir holding `files` (relative path → source).
fn app_dir(test: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ns-esm-test-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (rel, src) in files {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, src).unwrap();
    }
    dir
}

fn run_entry(runtime: &mut Runtime, dir: &PathBuf, entry: &str) {
    let path = dir.join(entry);
    let src = std::fs::read_to_string(&path).unwrap();
    runtime.run_module(&src, &path.to_string_lossy());
}

fn eval(runtime: &mut Runtime, expr: &str) -> String {
    runtime
        .eval_script_to_string(expr)
        .unwrap_or_else(|| "<no result>".to_string())
}

#[test]
fn chunks_import_meta_and_app_rooted_specifiers() {
    let dir = app_dir(
        "graph",
        &[
            (
                "bundle.mjs",
                "import { v } from './vendor.mjs?v=123';\n\
                 import { w } from '~/lib/w.mjs';\n\
                 import { r } from '/lib/r.mjs';\n\
                 globalThis.__esm = [v, w, r, import.meta.url.startsWith('file:///'), import.meta.url.endsWith('/bundle.mjs'), typeof import.meta.dirname].join(',');",
            ),
            ("vendor.mjs", "export const v = 'vendor';"),
            ("lib/w.mjs", "export const w = 'tilde';"),
            ("lib/r.mjs", "export const r = 'root';"),
        ],
    );
    let mut runtime = Runtime::new(".");
    let _ = crate::get_last_js_error();
    run_entry(&mut runtime, &dir, "bundle.mjs");
    assert_eq!(crate::get_last_js_error(), None);
    assert_eq!(eval(&mut runtime, "globalThis.__esm"), "vendor,tilde,root,true,true,string");
}

#[test]
fn top_level_throw_is_reported_not_swallowed() {
    let dir = app_dir(
        "throw",
        &[("bundle.mjs", "globalThis.__before = 1;\nthrow new Error('boom at top level');")],
    );
    let mut runtime = Runtime::new(".");
    let _ = crate::get_last_js_error();
    run_entry(&mut runtime, &dir, "bundle.mjs");
    let err = crate::get_last_js_error().expect("module evaluation error must be reported");
    assert!(err.contains("boom at top level"), "{err}");
}

#[test]
fn missing_import_reports_cannot_find_module() {
    let dir = app_dir("missing", &[("bundle.mjs", "import './nope.mjs';\nglobalThis.__ran = true;")]);
    let mut runtime = Runtime::new(".");
    let _ = crate::get_last_js_error();
    run_entry(&mut runtime, &dir, "bundle.mjs");
    let err = crate::get_last_js_error().expect("unresolvable import must be reported");
    assert!(err.contains("Cannot find module './nope.mjs'"), "{err}");
    assert_eq!(eval(&mut runtime, "String(globalThis.__ran)"), "undefined");
}

#[test]
fn unreachable_http_import_reports_the_url() {
    // A port nothing listens on, so a running dev server can't answer the import.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}/ns/core/index.js");
    let dir = app_dir("http", &[("bundle.mjs", &format!("import '{url}';"))]);
    let mut runtime = Runtime::new(".");
    let _ = crate::get_last_js_error();
    run_entry(&mut runtime, &dir, "bundle.mjs");
    let err = crate::get_last_js_error().expect("http import must be reported");
    assert!(err.contains(&format!("HTTP import failed: {url}")), "{err}");
}

#[test]
fn dynamic_import_rejects_with_the_real_error() {
    let dir = app_dir(
        "dyn-reject",
        &[
            ("bundle.mjs", "globalThis.__dir = import.meta.dirname;"),
            ("bad.mjs", "throw new TypeError('bad module');"),
        ],
    );
    let mut runtime = Runtime::new(".");
    run_entry(&mut runtime, &dir, "bundle.mjs");
    eval(
        &mut runtime,
        "import('./bad.mjs'.replace('.', globalThis.__dir)).then(() => globalThis.__r = 'resolved', (e) => globalThis.__r = e.name + ':' + e.message)",
    );
    assert_eq!(eval(&mut runtime, "globalThis.__r"), "TypeError:bad module");
}

#[test]
fn dynamic_import_waits_for_top_level_await() {
    let dir = app_dir(
        "dyn-tla",
        &[
            ("bundle.mjs", "globalThis.__dir = import.meta.dirname;"),
            ("tla.mjs", "await Promise.resolve();\nexport const late = 'after-await';"),
        ],
    );
    let mut runtime = Runtime::new(".");
    run_entry(&mut runtime, &dir, "bundle.mjs");
    eval(
        &mut runtime,
        "import('./tla.mjs'.replace('.', globalThis.__dir)).then((m) => globalThis.__r = m.late, (e) => globalThis.__r = 'rejected:' + e)",
    );
    assert_eq!(eval(&mut runtime, "globalThis.__r"), "after-await");
}

#[test]
fn dynamic_import_during_top_level_evaluation_of_a_module_it_imports() {
    // Vite code splitting: the entry imports a chunk at its top level, and the chunk imports
    // shared bindings back from the still evaluating entry.
    let dir = app_dir(
        "dyn-reentrant",
        &[
            (
                "bundle.mjs",
                "export const shared = 'shared';\n\
                 globalThis.__order = ['entry'];\n\
                 import('./bootstrap.mjs').then((m) => globalThis.__r = m.value, (e) => globalThis.__r = 'rejected:' + e);\n\
                 globalThis.__order.push('entry-end');",
            ),
            (
                "bootstrap.mjs",
                "import { shared } from './bundle.mjs';\n\
                 globalThis.__order.push('bootstrap');\n\
                 export const value = shared + '-bootstrap';",
            ),
        ],
    );
    let mut runtime = Runtime::new(".");
    run_entry(&mut runtime, &dir, "bundle.mjs");
    assert_eq!(eval(&mut runtime, "globalThis.__r"), "shared-bootstrap");
    assert_eq!(eval(&mut runtime, "globalThis.__order.join()"), "entry,entry-end,bootstrap");
}

#[test]
fn entry_passed_by_file_name_is_found_in_app_dir() {
    // Hosts pass `Path.GetFileName(entry)`; the runtime looks under <app_root>/app.
    let root = app_dir(
        "by-name",
        &[
            ("app/bundle.mjs", "import { v } from './vendor.mjs';\nglobalThis.__byName = v;"),
            ("app/vendor.mjs", "export const v = 'found';"),
        ],
    );
    let mut runtime = Runtime::new(&root.to_string_lossy());
    let _ = crate::get_last_js_error();
    let src = std::fs::read_to_string(root.join("app/bundle.mjs")).unwrap();
    runtime.run_module(&src, "bundle.mjs");
    assert_eq!(crate::get_last_js_error(), None);
    assert_eq!(eval(&mut runtime, "globalThis.__byName"), "found");
}

#[test]
fn text_encoder_decoder_utf8() {
    let mut runtime = Runtime::new(".");
    let got = eval(
        &mut runtime,
        r#"(function () {
            var bytes = new TextEncoder().encode('h\u20ac\ud83d\ude00');
            var d = new TextDecoder();
            var streamed = d.decode(bytes.subarray(0, 3), { stream: true }) + d.decode(bytes.subarray(3));
            var bom = new TextDecoder().decode(new Uint8Array([0xef, 0xbb, 0xbf, 0x41]));
            var fatal;
            try { new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([0xc3])); fatal = 'no-throw'; }
            catch (e) { fatal = e.name; }
            return [Array.prototype.join.call(bytes, ' '), streamed === 'h\u20ac\ud83d\ude00', bom, fatal,
                    new TextDecoder().decode(new Uint8Array([0xff])) === '\ufffd'].join('|');
        })()"#,
    );
    assert_eq!(got, "104 226 130 172 240 159 152 128|true|A|TypeError|true");
}

#[test]
fn ts_decorator_helpers_are_global_before_modules_run() {
    let dir = app_dir(
        "decorate",
        &[(
            "bundle.mjs",
            "function tag(t, k, d) { d.value = () => 'decorated'; return d; }\n\
             class C { m() { return 'plain'; } }\n\
             __decorate([tag], C.prototype, 'm', null);\n\
             globalThis.__deco = [typeof __extends, typeof __param, new C().m()].join(',');",
        )],
    );
    let mut runtime = Runtime::new(".");
    let _ = crate::get_last_js_error();
    run_entry(&mut runtime, &dir, "bundle.mjs");
    assert_eq!(crate::get_last_js_error(), None);
    assert_eq!(eval(&mut runtime, "globalThis.__deco"), "function,function,decorated");
}

#[test]
fn large_modules_get_a_bytecode_cache_that_later_runs_consume() {
    let mut src = String::from("let total = 0;\n");
    for i in 0..3000 {
        src.push_str(&format!("export function f{i}(x) {{ return x + {i}; }}\ntotal += f{i}(1);\n"));
    }
    src.push_str("globalThis.__cacheTotal = total;\n");
    assert!(src.len() >= 65536);
    let dir = app_dir("codecache", &[("bundle.mjs", &src)]);

    // LOG_DIR is process-wide and set once; use whatever the process already has.
    crate::set_log_dir(dir.join("LocalState").to_string_lossy().into_owned());
    let cache_dir = std::path::PathBuf::from(crate::log_dir_for_tests().expect("log dir")).join("v8-codecache");
    let cache_files = || -> Vec<std::path::PathBuf> {
        std::fs::read_dir(&cache_dir)
            .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().contains("bundle.mjs.")).collect())
            .unwrap_or_default()
    };
    for p in cache_files() {
        let _ = std::fs::remove_file(p);
    }

    let expected = (0..3000).map(|i| 1 + i).sum::<i64>().to_string();
    for run in 0..2 {
        let dir = dir.clone();
        let got = std::thread::spawn(move || {
            let mut runtime = Runtime::new(".");
            run_entry(&mut runtime, &dir, "bundle.mjs");
            eval(&mut runtime, "String(globalThis.__cacheTotal)")
        })
        .join()
        .unwrap();
        assert_eq!(got, expected, "run {run}");
        assert_eq!(cache_files().len(), 1, "run {run}: exactly one cache file for the bundle");
    }
}

#[test]
fn json_files_load_as_json_modules() {
    let dir = app_dir(
        "json",
        &[
            (
                "bundle.mjs",
                "import config from './config.json' with { type: 'json' };\n\
                 const server = await import('./dev-server.json', { with: { type: 'json' } });\n\
                 globalThis.__json = [config.name, config.list.length, server.default.origin].join(',');",
            ),
            ("config.json", "\u{feff}{ \"name\": \"app\", \"list\": [1, 2, 3] }"),
            ("dev-server.json", "{\"origin\":\"http://127.0.0.1:5173\",\"token\":\"t\"}"),
        ],
    );
    let mut runtime = Runtime::new(".");
    let _ = crate::get_last_js_error();
    run_entry(&mut runtime, &dir, "bundle.mjs");
    assert_eq!(crate::get_last_js_error(), None);
    assert_eq!(eval(&mut runtime, "globalThis.__json"), "app,3,http://127.0.0.1:5173");
}

#[test]
fn a_json_file_that_is_code_is_not_run() {
    let dir = app_dir(
        "json-code",
        &[
            ("bundle.mjs", "import x from './evil.json' with { type: 'json' };\nglobalThis.__ran = true;"),
            ("evil.json", "globalThis.__evil = true"),
        ],
    );
    let mut runtime = Runtime::new(".");
    let _ = crate::get_last_js_error();
    run_entry(&mut runtime, &dir, "bundle.mjs");
    let err = crate::get_last_js_error().expect("invalid JSON must fail the import");
    assert!(err.contains("is not valid JSON"), "{err}");
    assert_eq!(eval(&mut runtime, "String(globalThis.__evil)"), "undefined");
    assert_eq!(eval(&mut runtime, "String(globalThis.__ran)"), "undefined");
}

#[test]
fn timer_globals_exist_before_core_loads() {
    let mut runtime = Runtime::new(".");
    assert_eq!(
        eval(
            &mut runtime,
            "[typeof setTimeout, typeof setInterval, typeof clearTimeout, typeof clearInterval].join(',')"
        ),
        "function,function,function,function"
    );
}

fn js_path(dir: &PathBuf) -> String {
    dir.to_string_lossy().replace('\\', "/")
}

#[test]
fn builtin_modules_resolve_and_share_objects() {
    let mut runtime = Runtime::new(".");
    let got = eval(
        &mut runtime,
        r#"(function () {
            var nodeModule = require('node:module'), nsModule = require('ns:module');
            var nsUtil = require('ns:util'), nodeUtil = require('node:util');
            return [
                typeof nodeModule.createRequire, nodeModule !== nsModule, Object.isFrozen(nodeModule),
                nodeModule.createRequire === nsModule.createRequire,
                nsUtil.TextEncoder === globalThis.TextEncoder, nsUtil.TextDecoder === globalThis.TextDecoder,
                nodeUtil.inspect === nsUtil.inspect, nodeUtil.format === nsUtil.format,
                typeof require('node:url').fileURLToPath, typeof require('ns:runtime').getConfig,
                typeof nsModule.createPumpingRequire, typeof nsModule.setHttpCacheEnabled,
                typeof nsModule.clearHttpCache, typeof nsModule.setDevBootComplete,
                require('ns:util') === nsUtil
            ].join(',');
        })()"#,
    );
    assert_eq!(got, "function,true,true,true,true,true,true,true,function,function,function,function,function,function,true");
}

#[test]
fn unknown_builtins_throw_no_such_builtin() {
    let dir = app_dir(
        "unknown-builtin",
        &[
            ("bundle.mjs", "globalThis.__dir = import.meta.dirname;"),
            ("bad.mjs", "import 'ns:nope';"),
        ],
    );
    let mut runtime = Runtime::new(".");
    run_entry(&mut runtime, &dir, "bundle.mjs");
    assert_eq!(
        eval(&mut runtime, "try { require('node:nope'); 'no' } catch (e) { e.message }"),
        "No such built-in module: node:nope"
    );
    eval(&mut runtime, "import('ns:missing').then(() => globalThis.__r1 = 'resolved', (e) => globalThis.__r1 = e.message)");
    assert_eq!(eval(&mut runtime, "globalThis.__r1"), "No such built-in module: ns:missing");
    eval(
        &mut runtime,
        "import('./bad.mjs'.replace('.', globalThis.__dir)).then(() => globalThis.__r2 = 'resolved', (e) => globalThis.__r2 = e.message)",
    );
    assert!(eval(&mut runtime, "globalThis.__r2").contains("No such built-in module: ns:nope"));
}

#[test]
fn builtins_import_statically_with_named_and_default_exports() {
    let dir = app_dir(
        "builtin-static",
        &[(
            "bundle.mjs",
            "import { createRequire as __nsCreateRequire } from \"node:module\";const require = __nsCreateRequire(\"app:///\");\n\
             import nodeModule from 'node:module';\n\
             import util, { inspect, format, TextDecoder as TD } from 'ns:util';\n\
             import { fileURLToPath } from 'node:url';\n\
             import runtime from 'ns:runtime';\n\
             const ns = await import('ns:module');\n\
             globalThis.__builtins = [typeof require, nodeModule.createRequire === __nsCreateRequire, util.inspect === inspect,\n\
               TD === globalThis.TextDecoder, format('%s=%d', 'a', 7), typeof fileURLToPath, typeof runtime.setConfig,\n\
               ns.default.createRequire === ns.createRequire, require('ns:util') === util].join(',');",
        )],
    );
    let mut runtime = Runtime::new(".");
    let _ = crate::get_last_js_error();
    run_entry(&mut runtime, &dir, "bundle.mjs");
    assert_eq!(crate::get_last_js_error(), None);
    assert_eq!(eval(&mut runtime, "globalThis.__builtins"), "function,true,true,true,a=7,function,function,true,true");
}

#[test]
fn ns_native_namespaces_are_lazy_views_of_winrt_types() {
    let mut runtime = Runtime::new(".");
    let got = eval(
        &mut runtime,
        r#"(function () {
            var native = require('ns:native');
            var F = native.namespace('ns:native/windows/Windows.Foundation');
            var err = function (f) { try { f(); return 'no-throw'; } catch (e) { return e.name; } };
            return [
                F === require('ns:native/windows/Windows.Foundation'),
                F.Uri === Windows.Foundation.Uri,
                native.resolve('ns:native/windows/Windows.Foundation/Uri') === Windows.Foundation.Uri,
                F.TimeSpan === Windows.Foundation.TimeSpan,
                String(F.Collections), 'Collections' in F, 'Uri' in F, 'Nope' in F,
                String(native.tryResolve('ns:native/windows/Windows.Foundation/Nope')),
                Object.keys(F).length, Object.getPrototypeOf(F) === Object.prototype,
                err(function () { 'use strict'; F.Uri = 1; }),
                err(function () { 'use strict'; delete F.Uri; }),
                (function () { 'use strict'; return delete F.Nope; })(),
                err(function () { 'use strict'; delete F.TimeSpan; }),
                err(function () { Object.freeze(F); }),
                String(native.namespace('ns:native/android/android.view').View),
                err(function () { native.namespace('ns:native/windows'); }),
                err(function () { native.namespace('ns:native/windows/Windows.Foundation/Uri'); }),
                err(function () { require('ns:native/windows/Windows.Foundation/Uri'); }),
                err(function () { native.resolve('ns:native/windows/Windows.Foundation/Nope'); })
            ].join(',');
        })()"#,
    );
    assert_eq!(
        got,
        "true,true,true,true,undefined,false,true,false,undefined,0,true,TypeError,TypeError,true,TypeError,TypeError,undefined,TypeError,TypeError,Error,Error"
    );
}

#[test]
fn ns_native_and_ns_interop_import_statically() {
    let dir = app_dir(
        "ns-native-static",
        &[(
            "bundle.mjs",
            "import Foundation from 'ns:native/windows/Windows.Foundation';\n\
             import { namespace, tryResolve } from 'ns:native';\n\
             import interop, { NativeClass, initializer } from 'ns:interop';\n\
             globalThis.__nsNative = [Foundation === namespace('ns:native/windows/Windows.Foundation'),\n\
               Foundation.Uri === tryResolve('ns:native/windows/Windows.Foundation/Uri'),\n\
               NativeClass === globalThis.NativeClass, typeof initializer.args, typeof initializer.native,\n\
               Object.isFrozen(interop), Object.isFrozen(initializer)].join(',');",
        )],
    );
    let mut runtime = Runtime::new(".");
    let _ = crate::get_last_js_error();
    run_entry(&mut runtime, &dir, "bundle.mjs");
    assert_eq!(crate::get_last_js_error(), None);
    assert_eq!(eval(&mut runtime, "globalThis.__nsNative"), "true,true,true,symbol,symbol,true,true");
}

#[test]
fn create_require_argument_contract() {
    let dir = app_dir("create-require", &[("lib/dep.js", "module.exports = 'dep';")]);
    let base = js_path(&dir);
    let mut runtime = Runtime::new(".");
    let got = eval(
        &mut runtime,
        &format!(
            r#"(function () {{
                var cr = require('node:module').createRequire, base = '{base}';
                var err = function (f) {{ try {{ f(); return 'no-throw'; }} catch (e) {{ return e.name + ':' + e.message; }} }};
                return [
                    cr(base + '/lib/')('./dep.js'),
                    cr(base + '/lib/any.js')('./dep.js'),
                    cr(require('node:url').pathToFileURL(base + '/lib/x.js'))('./dep.js'),
                    cr(require('node:url').pathToFileURL(base + '/lib/x.js').href)('./dep.js'),
                    err(function () {{ cr('relative/path.js'); }}),
                    err(function () {{ cr(42); }}),
                    err(function () {{ cr('http://localhost/x.js'); }}).split(':')[0],
                    err(function () {{ cr(base + '/')(7); }})
                ].join('|');
            }})()"#
        ),
    );
    let msg = "TypeError:The argument 'filename' must be a file URL object, file URL string, or absolute path string.";
    assert_eq!(
        got,
        format!("dep|dep|dep|dep|{msg}|{msg}|TypeError|TypeError:The \"id\" argument must be of type string. Received type number (7)")
    );
}

#[test]
fn pumping_require_settles_top_level_await() {
    let dir = app_dir(
        "pumping",
        &[
            ("timer.mjs", "await new Promise((r) => setTimeout(r, 20));\nexport const late = 'after-timer';"),
            ("plain.mjs", "await new Promise((r) => setTimeout(r, 20));\nexport const late = 'plain';"),
            ("slow.mjs", "await new Promise((r) => setTimeout(r, 60000));\nexport const late = 'slow';"),
            ("slower.mjs", "await new Promise((r) => setTimeout(r, 60000));\nexport const late = 'slower';"),
            ("sync.mjs", "export const v = 'sync';"),
        ],
    );
    let base = js_path(&dir);
    let mut runtime = Runtime::new(".");
    runtime.register_delegate_isolate_ptr();
    let got = eval(
        &mut runtime,
        &format!(
            r#"(function () {{
                var m = require('ns:module'), base = '{base}/';
                var err = function (f) {{ try {{ f(); return 'no-throw'; }} catch (e) {{ return e.message; }} }};
                var pumping = m.createPumpingRequire(base, {{ deadlineSeconds: 5 }});
                var pending = m.createPumpingRequire(base, {{ deadlineSeconds: 0.05, onTimeout: 'return-pending' }});
                var timeout = m.createPumpingRequire(base, {{ deadlineSeconds: 0.05 }});
                return [
                    pumping('./timer.mjs').late,
                    m.createRequire(base)('./sync.mjs').v,
                    err(function () {{ m.createRequire(base)('./plain.mjs'); }}).indexOf('top-level await') >= 0,
                    typeof pending('./slow.mjs'),
                    err(function () {{ timeout('./slower.mjs'); }}).indexOf('Top-level await timed out for ES module') === 0,
                    err(function () {{ m.createPumpingRequire(base, {{ deadlineSeconds: 0 }}); }}),
                    err(function () {{ m.createPumpingRequire(base, {{ onTimeout: 'x' }}); }}),
                    err(function () {{ m.createPumpingRequire(base, {{ pumpRunLoop: 1 }}); }})
                ].join('|');
            }})()"#
        ),
    );
    assert_eq!(
        got,
        "after-timer|sync|true|object|true|\
         createPumpingRequire: 'deadlineSeconds' must be a positive finite number|\
         createPumpingRequire: 'onTimeout' must be 'throw' or 'return-pending'|\
         createPumpingRequire: 'pumpRunLoop' must be a boolean"
    );
}

#[test]
fn text_decoder_labels_utf16_and_errors() {
    let mut runtime = Runtime::new(".");
    let got = eval(
        &mut runtime,
        r#"(function () {
            var err = function (f) { try { f(); return 'no-throw'; } catch (e) { return e.name + ':' + e.message; } };
            var le = new TextDecoder('utf-16le'), be = new TextDecoder('UTF-16BE');
            var streamed = le.decode(new Uint8Array([0x3d, 0xd8]), { stream: true }) + le.decode(new Uint8Array([0x00, 0xde]));
            var into = new TextEncoder().encodeInto('h\u20ac', new Uint8Array(2));
            return [
                new TextDecoder('unicode-1-1-utf-8').encoding, le.encoding, be.encoding,
                streamed === '\ud83d\ude00', be.decode(new Uint8Array([0xfe, 0xff, 0x00, 0x41])),
                new TextDecoder('utf-8', { ignoreBOM: true }).decode(new Uint8Array([0xef, 0xbb, 0xbf, 0x41])).length,
                into.read + '/' + into.written,
                err(function () { new TextDecoder('latin2'); }),
                err(function () { new TextDecoder('utf-16le', { fatal: true }).decode(new Uint8Array([0x00, 0xd8])); }),
                err(function () { TextDecoder(); }).split(':')[0],
                Object.prototype.toString.call(new TextEncoder())
            ].join('|');
        })()"#,
    );
    assert_eq!(
        got,
        "utf-8|utf-16le|utf-16be|true|A|2|1/1|RangeError:The encoding \"latin2\" is not supported|\
         TypeError:The encoded data was not valid|TypeError|[object TextEncoder]"
    );
}

#[test]
fn ns_runtime_config_and_node_url() {
    let mut runtime = Runtime::new(".");
    let got = eval(
        &mut runtime,
        r#"(function () {
            var rt = require('ns:runtime'), url = require('node:url');
            var err = function (f) { try { f(); return 'no-throw'; } catch (e) { return e.name + ':' + e.message; } };
            rt.setConfig('releasedObjectPolicy', 'throw');
            var policy = rt.getConfig('releasedObjectPolicy');
            rt.setConfig('releasedObjectPolicy', 'report');
            rt.setConfig('debug', 'esm,fetch');
            var debug = rt.getConfig('debug');
            rt.setConfig('debug', '');
            return [
                policy, debug, rt.getConfig('debug') === '',
                err(function () { rt.setConfig('releasedObjectPolicy', 'x'); }),
                err(function () { rt.getConfig('nope'); }),
                url.fileURLToPath('file:///C:/a%20b/c.js'),
                url.pathToFileURL('C:\\a b\\c.js').href,
                err(function () { url.fileURLToPath('http://x/y'); })
            ].join('|');
        })()"#,
    );
    assert_eq!(
        got,
        "throw|esm,fetch|true|TypeError:'releasedObjectPolicy' must be 'report' or 'throw'|\
         TypeError:Unknown runtime config key: 'nope'|C:\\a b\\c.js|file:///C:/a%20b/c.js|TypeError:The URL must be of scheme file"
    );
}

fn settle(runtime: &mut Runtime, global: &str) -> String {
    for _ in 0..300 {
        crate::timers::pump();
        let got = eval(runtime, &format!("String(globalThis.{global})"));
        if got != "undefined" {
            return got;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    "timeout".into()
}

#[test]
fn require_esm_refuses_before_evaluating_and_evicts_on_timeout() {
    let dir = app_dir(
        "require-esm-rules",
        &[
            ("tla.mjs", "globalThis.__tlaRan = 1;\nawait new Promise((r) => setTimeout(r, 10));\nexport const late = 'late';"),
            ("tla-root.mjs", "import { late } from './tla.mjs';\nexport const v = 'root:' + late;"),
            ("dep.mjs", "export const d = 'D';"),
            ("sync.mjs", "import { d } from './dep.mjs';\nexport const v = 'sync:' + d;"),
            ("micro.mjs", "globalThis.__microRan = 1;\nawait null;\nexport const m = 1;"),
            ("hang.mjs", "globalThis.__hang = (globalThis.__hang || 0) + 1;\nawait new Promise(() => {});\nexport const x = 1;"),
        ],
    );
    let base = js_path(&dir);
    let mut runtime = Runtime::new(".");
    runtime.register_delegate_isolate_ptr();
    let setup = format!(
        "var m = require('ns:module'), base = '{base}/';\n\
         var err = function (f) {{ try {{ f(); return 'no-throw'; }} catch (e) {{ return e.message; }} }};"
    );
    eval(&mut runtime, &setup);

    let refusal = eval(&mut runtime, "err(function () { m.createRequire(base)('./tla-root.mjs'); })");
    assert!(
        refusal.starts_with("require() cannot load ES module '")
            && refusal.ends_with("tla-root.mjs': the module graph contains top-level await. Use import() or createPumpingRequire from ns:module instead."),
        "{refusal}"
    );
    assert_eq!(eval(&mut runtime, "String(globalThis.__tlaRan)"), "undefined");
    eval(&mut runtime, "import(base + 'tla-root.mjs').then(function (ns) { globalThis.__imported = ns.v; }, function (e) { globalThis.__imported = 'err:' + e.message; })");
    assert_eq!(settle(&mut runtime, "__imported"), "root:late");

    eval(
        &mut runtime,
        "Promise.resolve().then(function () {\n\
           globalThis.__inMicrotask = [m.createRequire(base)('./sync.mjs').v,\n\
             err(function () { m.createPumpingRequire(base)('./micro.mjs'); }).indexOf('from inside a microtask') > 0,\n\
             String(globalThis.__microRan)].join('|');\n\
         })",
    );
    assert_eq!(settle(&mut runtime, "__inMicrotask"), "sync:D|true|undefined");

    let timeout = eval(&mut runtime, "err(function () { m.createPumpingRequire(base, { deadlineSeconds: 0.05 })('./hang.mjs'); })");
    assert!(timeout.starts_with("Top-level await timed out for ES module "), "{timeout}");
    assert_eq!(eval(&mut runtime, "String(globalThis.__hang)"), "1");
    eval(&mut runtime, "import(base + 'hang.mjs'); 0");
    assert_eq!(eval(&mut runtime, "String(globalThis.__hang)"), "2");
}
