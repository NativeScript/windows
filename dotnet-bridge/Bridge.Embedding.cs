using System;
using System.Runtime.InteropServices;
using System.Threading;

namespace NativeScriptBridge;

// For apps that already run on .NET and load the JS runtime as a native library (Tizen), instead
// of the runtime finding and starting .NET itself.
public static partial class Bridge
{
    /// The bridge's native entry points: `EntryPoints` in the runtime's dotnet-interop crate.
    [StructLayout(LayoutKind.Sequential)]
    public struct EntryPoints
    {
        public IntPtr Invoke;
        public IntPtr InvokeBinary;
        public IntPtr Free;
        public IntPtr RegisterJsCallback;
        public IntPtr RegisterJsCallbackRelease;
    }

    public static unsafe EntryPoints GetEntryPoints() => new()
    {
        Invoke = (IntPtr)(delegate* unmanaged[Cdecl]<byte*, int, byte**, int*, int>)&Invoke,
        InvokeBinary = (IntPtr)(delegate* unmanaged[Cdecl]<byte*, int, byte**, int*, int>)&InvokeBinary,
        Free = (IntPtr)(delegate* unmanaged[Cdecl]<byte*, void>)&Free,
        RegisterJsCallback = (IntPtr)(delegate* unmanaged[Cdecl]<delegate* unmanaged[Cdecl]<int, byte*, int, byte**, int*, void>, int>)&RegisterJsCallback,
        RegisterJsCallbackRelease = (IntPtr)(delegate* unmanaged[Cdecl]<delegate* unmanaged[Cdecl]<int, void>, int>)&RegisterJsCallbackRelease,
    };

    private sealed record UiContext(SynchronizationContext Context, int ThreadId);

    private static UiContext? s_uiContext;

    /// Makes the calling thread the UI thread, reached through `context`. Hosts with a WinUI, UWP or
    /// WPF dispatcher don't need it.
    public static void SetUIContext(SynchronizationContext? context) =>
        Volatile.Write(ref s_uiContext, context is null ? null : new UiContext(context, Environment.CurrentManagedThreadId));

    private static bool TryUIContextInvoke(Action action)
    {
        if (Volatile.Read(ref s_uiContext) is not { } ui) return false;
        if (Environment.CurrentManagedThreadId == ui.ThreadId)
        {
            action();
            return true;
        }
        System.Runtime.ExceptionServices.ExceptionDispatchInfo? thrown = null;
        // Post and wait: not every context's Send waits for the callback.
        using var done = new ManualResetEventSlim(false);
        ui.Context.Post(_ =>
        {
            try { action(); }
            catch (Exception e) { thrown = System.Runtime.ExceptionServices.ExceptionDispatchInfo.Capture(e); }
            finally { done.Set(); }
        }, null);
        done.Wait();
        thrown?.Throw();
        return true;
    }
}
