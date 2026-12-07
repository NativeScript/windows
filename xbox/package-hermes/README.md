# @nativescript/xbox-hermes (alpha)

The NativeScript runtime for Xbox on **Hermes** instead of V8. It's the same UWP host, manifest and
`ns run xbox` workflow as [@nativescript/xbox](../package/README.md); only the JS engine differs.
Install it in place of `@nativescript/xbox`:

```sh
npm i -D @nativescript/xbox-hermes
```

See [@nativescript/xbox](../package/README.md) for setup, configuration, plugins and limitations.

Hermes specifics:

- `let` and `const` are function-scoped, not block-scoped: this Hermes build has no ES6 block
  scoping. A closure created in a loop sees the loop variable's last value, not the value from its
  own iteration. Code that relies on per-iteration bindings misbehaves (some UI libraries do), so
  test your app, or use `@nativescript/xbox-quickjs`.
- The app depends on the `Microsoft.VCLibs.140.00` framework package (Hermes uses the app VC++
  runtime). The manifest template declares it, and consoles have it installed.

Build: `pwsh -File ../package/build.ps1 -Engine hermes` (Windows, Visual Studio C++ tools).
