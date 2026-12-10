# @nativescript/xbox (alpha)

Run NativeScript apps on Xbox Series X|S and Xbox One consoles in Developer Mode.

The package is a prebuilt UWP host: system XAML (`Windows.UI.Xaml`) and V8 in jitless mode, because consoles don't
allow JIT. `ns run xbox` stages the host, your bundled app and your plugins' Xbox natives into a folder. It uploads
that folder to the console over Windows Device Portal, registers it and launches it. Nothing is compiled, so you can
develop and deploy from macOS, Linux or Windows.

## Requirements

- A console in **Developer Mode**. Install the *Xbox Dev Mode* app from the Store on the console; activation needs a
  Microsoft Partner Center developer account.
- In **Dev Home**, turn on *Remote Access* (Device Portal), set a username and password, and note the console's IP.
- Node 20+ and the NativeScript CLI with Xbox support.

## Getting started

```sh
npm i -g nativescript
ns create myapp --vite
cd myapp
npm i -D @nativescript/xbox

export NS_XBOX_HOST=192.168.1.20      # the console's IP (Device Portal on port 11443)
export NS_XBOX_USER=me                # the Device Portal credentials from Dev Home
export NS_XBOX_PASSWORD=secret

ns run xbox
```

`ns run xbox` streams `console.log` output. With Vite the app loads its code from the dev server on your machine and
hot-reloads your changes (the console has to reach your machine on the dev server's port, 5173 by default); with
webpack the CLI syncs the changed files and restarts the app. Only debug builds load modules over HTTP: a release build
needs `security.allowRemoteModules` in `nativescript.config.ts`.

### Engines

| package | engine |
|---|---|
| `@nativescript/xbox` | V8, jitless |
| `@nativescript/xbox-quickjs` | QuickJS |
| `@nativescript/xbox-hermes` | Hermes; `let`/`const` are function-scoped (see its README) |

Install one of them. All three share the host, the manifest and the plugin natives; only `nativescript.dll` differs.

Vite and webpack both work. Files resolve as `x.xbox.ts`, then `x.windows.ts`, then `x.ts`. `__XBOX__` and
`__WINDOWS__` are both true on Xbox, so code written for Windows runs unchanged, and `__XBOX__` marks code that's only
for Xbox.

### Configuration

`nativescript.config.ts`:

```ts
xbox: {
  id: 'com.example.myapp',      // package name: 3-50 letters, digits, dots or dashes (defaults to `id`)
  displayName: 'My App',        // defaults to appName or the project name
  publisher: 'CN=...',          // Store builds: Package/Identity/Publisher from Partner Center
  publisherDisplayName: 'Me',   // Store builds: the publisher display name from Partner Center
  sourceProtect: true,          // release builds seal the app's scripts into app.nsbundle
}
```

`ns build xbox --release` writes an unsigned `.msixupload` to `platforms/xbox/<project>/AppPackages/` on any OS;
Partner Center signs it on submission. Set `id`, `publisher` and `publisherDisplayName` to the values under
*Product identity* in Partner Center first. `--source-protect` turns on `sourceProtect` for one build.

`App_Resources/Xbox/` (the first `ns run xbox` creates it):

| path | |
|---|---|
| `Assets/` | tile, logo and splash images (override the runtime's) |
| `AppxManifest.xml` | optional, replaces the runtime's manifest template; copy `framework/AppxManifest.template.xml` and keep its `__APP_ID__`, `__APP_NAME__`, `__APP_VERSION__`, `__APP_PUBLISHER__`, `__APP_PUBLISHER_DISPLAY_NAME__` and `__EXTENSIONS__` placeholders. Use it to add capabilities or change the colors. |

The app's version comes from `package.json`, formatted as `a.b.c.0`.

## Plugins

Plugins that use only JavaScript work as they are. Plugins with native code need an Xbox build in
`platforms/xbox/x64/`, and their `package.json` must list `"xbox"` under `nativescript.platforms`. These ship one:
`@nativescript/core` (NativeScript.Widgets), `@nativescript/font-manager`, `@triniwiz/nativescript-masonkit`, and `@nativescript/canvas`
(2D, WebGL, WebGPU) with `canvas-svg`, `canvas-media`, `canvas-gamepad` and `audio-context`.

### For plugin authors

Put the plugin's UWP binaries in `platforms/xbox/x64/`:

- **WinRT components** (`Foo.dll` + `Foo.winmd`). The CLI reads the `.winmd` and registers every runtime class in the
  app manifest. Build C++/WinRT components against system XAML (`Windows.UI.Xaml`), not WinUI 3.
- **Node-API addons** (`foo.node`), loaded with `system_lib://foo.node`. The host exe exports the runtime's Node-API
  (as forwarders to `nativescript.dll`), so addons built with napi-rs work on every engine.
- Any other DLLs they load.

Everything in that folder is copied next to the host exe.

Custom native code (C++/WinRT, or C# compiled ahead of time with Native AOT) has to be built on Windows with
Visual Studio. The runtime's .NET interop doesn't work on Xbox: it hosts CoreCLR, which needs a JIT.

## Limitations (alpha)

- V8 runs **jitless**: hot JavaScript is about 1.5-4x slower, and there is no WebAssembly. QuickJS and Hermes are
  interpreters too.
- No .NET interop, no WebView, and no Win32 callback interop (libffi closures need executable memory).
- The UI is 960x540 effective pixels (scaled to the TV).
- The B button goes to the app; it doesn't navigate back to Home.
- No debugger: Chrome DevTools can't attach to an app on the console. Use `console.log` and the logs below.
- Publishing to the Store needs a Partner Center account; games also need ID@Xbox or the Xbox Creators Program.

## Troubleshooting

The host writes `LocalState\host.log` (startup and JS errors) and `LocalState\console.log` (console and native
stderr). Read them in Device Portal under *File explorer* > *LocalAppData* > your app.

## Building this package

On Windows with Visual Studio (C++ x64 tools and the Windows SDK) and Rust:

```powershell
cd xbox/package
npm run build      # builds xbox/host and the runtime DLL, stages framework/host (+ OneCore VC++ runtime)
npm pack
```

`build.ps1 -Engine quickjs|hermes` builds `xbox/package-quickjs` or `xbox/package-hermes` instead (QuickJS also needs
clang-cl from LLVM). `framework/host` is build output and isn't committed. PDBs go to `symbols/`, for symbolizing
console crash dumps.

Releases: an `xbox-v*` tag publishes all three packages at the tag's version (`.github/workflows/npm_release.yml`).

Repo layout: `xbox/host` (the UWP host crate, engine-agnostic: it loads `nativescript.dll`), `xbox/package` (this
npm package), `xbox/package-quickjs` and `xbox/package-hermes`, and `xbox/examples/raw-winrt` (a demo that builds
XAML from WinRT with no core).
