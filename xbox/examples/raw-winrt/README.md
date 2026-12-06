# raw-winrt

Builds a `Windows.UI.Xaml` UI straight from WinRT, with no `@nativescript/core`, plus canvas demos (2D, WebGL,
WebGPU, audio, SVG, gamepad). It's useful for checking the runtime and the native addons on a console on their own.

To run it, stage it as an app's `app/` folder: `main.js` and this `package.json`, whose `main` the host runs. Use
`AppxManifest.xml` as the manifest (fixed identity `org.nativescript.xboxhost`), and copy the canvas addons next to the
host. The `//@step` comments are left over from a bisect mode the host no longer has.
