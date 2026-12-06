# @nativescript/xbox-quickjs (alpha)

The NativeScript runtime for Xbox on **QuickJS** instead of V8. It's the same UWP host, manifest and
`ns run xbox` workflow as [@nativescript/xbox](../package/README.md); only the JS engine differs.
Install it in place of `@nativescript/xbox`:

```sh
npm i -D @nativescript/xbox-quickjs
```

See [@nativescript/xbox](../package/README.md) for setup, configuration, plugins and limitations.

Build: `pwsh -File ../package/build.ps1 -Engine quickjs` (Windows, Visual Studio C++ tools).
