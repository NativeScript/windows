using System;
using System.Runtime.InteropServices;
using System.Threading;
using Windows.ApplicationModel;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.Storage;

namespace __PROJECT_NAME__
{
    public interface INativeScriptApp
    {
        Microsoft.UI.Xaml.Window MainWindow { get; }
        Microsoft.UI.Xaml.Window Window { get; }
        bool ExitSupported { get; }
        void RequestShutdown();
    }

    sealed partial class App : Application, INativeScriptApp
    {
        private const string LastLaunchArgsKey = "LastLaunchArgs";
        private readonly RuntimeHost _runtimeHost = new RuntimeHost();
        private readonly DispatcherQueue _dispatcherQueue;
        private static volatile App _instance;
        private int _shutdownRequested;

        internal static App Instance => _instance;
        internal static Window CurrentWindow { get; private set; }
        public Window MainWindow => CurrentWindow;
        public Window Window => CurrentWindow;
        public bool ExitSupported => true;

         enum AppEventKind
        {
            Activated = 1,
            Deactivated = 2,
            Shown = 3,
            Hidden = 4,
            UncaughtError = 5,
            Exit = 6,
            ExitSupported = 7
        }

        public App()
        {
            _dispatcherQueue = DispatcherQueue.GetForCurrentThread();
            UseFullPriPathWhenUnpackaged();
			this.InitializeComponent();
            CrashDiagnostics.InstallGlobalHandlers();
            this.UnhandledException += OnUnhandledException;
            // Publish before creating CurrentWindow because WinUI can trigger OnLaunched synchronously.
            _instance = this;
			CurrentWindow ??= new Window();

            CurrentWindow.AppWindow.Destroying += OnWindowDestroying;
            CurrentWindow.Activated += OnWindowActivated;
            CurrentWindow.VisibilityChanged += OnWindowVisibilityChanged;
        }

        /// Unpackaged, XAML's default ResourceManager has Windows App SDK 1.6's MRM build the
        /// resources.pri path one character short (microsoft/WindowsAppSDK#6883), which corrupts
        /// the heap for some exe directory lengths. One opened from the full path skips that.
        private void UseFullPriPathWhenUnpackaged()
        {
            try
            {
                _ = Package.Current;
                return;
            }
            catch (InvalidOperationException) { }
            var pri = System.IO.Path.Combine(AppContext.BaseDirectory, "resources.pri");
            if (!System.IO.File.Exists(pri)) return;
            this.ResourceManagerRequested += (_, args) =>
                args.CustomResourceManager = new Microsoft.Windows.ApplicationModel.Resources.ResourceManager(pri);
        }

        protected override async void OnLaunched(LaunchActivatedEventArgs e)
        {
            _runtimeHost.Initialize();

#if DEBUG
            DevSessionWatchdog.Start(_dispatcherQueue);
#endif

            // Show crash report from the previous run if one exists.
            try
            {
                var panicLogPath = System.IO.Path.Combine(
                    RuntimeHost.LocalFolderPath, "nativescript-panic.log");
                if (System.IO.File.Exists(panicLogPath))
                {
                    var content = System.IO.File.ReadAllText(panicLogPath);
                    System.IO.File.Delete(panicLogPath);
                    if (!string.IsNullOrWhiteSpace(content))
                        await CrashDiagnostics.ShowCrashDialogAsync("Crash from previous run", content);
                }
            }
            catch { }

            if (Volatile.Read(ref _shutdownRequested) != 0)
            {
                return;
            }

            string jsError = null;
            try
            {
                _runtimeHost.RunMainScript();
                if (Volatile.Read(ref _shutdownRequested) != 0)
                {
                    return;
                }
                // Tells the app the host supports clean shutdown once its last window closes.
                _runtimeHost.NotifyAppEvent((int)AppEventKind.ExitSupported, null);
                jsError = _runtimeHost.GetLastJsError();
                if (!string.IsNullOrEmpty(jsError) && Volatile.Read(ref _shutdownRequested) == 0)
                {
                    CrashDiagnostics.WriteMessage("JS Error", jsError);
                    var report = CrashDiagnostics.BuildErrorReport(null, jsError);
                    CrashDiagnostics.WriteToTraceLog(report);
                    await CrashDiagnostics.ShowCrashDialogAsync("JavaScript Error", report);
                }
            }
            catch (Exception scriptEx)
            {
                jsError = _runtimeHost.GetLastJsError();
                System.Diagnostics.Debug.WriteLine($"[NativeScript] Script exception: {scriptEx.Message}");
                CrashDiagnostics.WriteExceptionReport("RunMainScript", scriptEx, null);
                var report = CrashDiagnostics.BuildErrorReport(scriptEx, jsError);
                CrashDiagnostics.WriteToTraceLog(report);
                if (Volatile.Read(ref _shutdownRequested) == 0)
                {
                    await CrashDiagnostics.ShowCrashDialogAsync("Script Execution Error", report);
                }
            }

            if (Volatile.Read(ref _shutdownRequested) != 0)
            {
                return;
            }

            void ShowMainWindow()
            {
                if (Volatile.Read(ref _shutdownRequested) != 0)
                {
                    return;
                }

                StartPump();
#if DEBUG
                _runtimeHost.WatchLiveSync(_dispatcherQueue);
#endif

                try
                {
                    if (CurrentWindow?.Content != null)
                    {
                        CurrentWindow.Activate();
                    }
                }
                catch { }
            }

            // After any await, the continuation may run on a thread pool thread.
            // Schedule all UI-thread-required operations through the dispatcher queue.
            if (_dispatcherQueue?.HasThreadAccess == true)
            {
                ShowMainWindow();
            }
            else
            {
                _dispatcherQueue?.TryEnqueue(ShowMainWindow);
            }
        }

        public void RequestShutdown()
        {
            if (Volatile.Read(ref _shutdownRequested) != 0)
            {
                return;
            }

            // Always marshal through the dispatcher so any active JS/Rust call frame
            // unwinds before NotifyAppEvent(Exit) and runtime disposal run.
            _dispatcherQueue?.TryEnqueue(DispatcherQueuePriority.Normal, BeginShutdownOnUIThread);
        }

        private void OnWindowDestroying(AppWindow sender, object args)
        {
            RequestShutdown();
        }

        private void BeginShutdownOnUIThread()
        {
            if (Interlocked.Exchange(ref _shutdownRequested, 1) != 0)
            {
                return;
            }

            StopPump();

            var window = CurrentWindow;
            if (window != null)
            {
                try
                {
                    window.AppWindow.Destroying -= OnWindowDestroying;
                    window.Activated -= OnWindowActivated;
                    window.VisibilityChanged -= OnWindowVisibilityChanged;
                }
                catch { }
            }

            _runtimeHost.NotifyAppEvent((int)AppEventKind.Exit, null);
            try { ApplicationData.Current.LocalSettings.Values[LastLaunchArgsKey] = string.Empty; }
            catch (InvalidOperationException) { } // unpackaged: no ApplicationData

            if (_dispatcherQueue == null || !_dispatcherQueue.TryEnqueue(DispatcherQueuePriority.Normal, Shutdown))
            {
                Shutdown();
            }
        }

        [DllImport("user32.dll")]
        private static extern void PostQuitMessage(int exitCode);

        private void Shutdown()
        {
            _instance = null;

            var window = CurrentWindow;
            if (window != null)
            {
                CurrentWindow = null;
                try { window.Close(); }
                catch { }
            }

            try
            {
                // Close any remaining visible WinUI windows before tearing down the runtime
                // so XAML Unloaded/Closed callbacks don't fire into a disposed isolate.
                try { this.Exit(); }
                catch { }

                _runtimeHost.Dispose();
            }
            finally
            {
                // WinUI ignores Application.Exit() while no activated window is open
                // (microsoft-ui-xaml#5931), so end the message loop directly.
                PostQuitMessage(0);
            }
        }

        private void OnWindowActivated(object sender, WindowActivatedEventArgs e)
        {
            if (Volatile.Read(ref _shutdownRequested) != 0)
            {
                return;
            }
            var kind = e.WindowActivationState == WindowActivationState.Deactivated ? AppEventKind.Deactivated : AppEventKind.Activated;
            _runtimeHost.NotifyAppEvent((int)kind, null);
        }

        private void OnWindowVisibilityChanged(object sender, WindowVisibilityChangedEventArgs e)
        {
            if (Volatile.Read(ref _shutdownRequested) != 0)
            {
                return;
            }
            var kind = e.Visible ? AppEventKind.Shown : AppEventKind.Hidden;
            _runtimeHost.NotifyAppEvent((int)kind, null);
        }

        private void OnUnhandledException(object sender, Microsoft.UI.Xaml.UnhandledExceptionEventArgs e)
        {
            e.Handled = true;
            if (Volatile.Read(ref _shutdownRequested) != 0)
            {
                return;
            }
            var jsError = _runtimeHost.GetLastJsError();

            var message = e.Message ?? jsError ?? "Unhandled exception";
            _runtimeHost.NotifyAppEvent((int)AppEventKind.UncaughtError, message);

            CrashDiagnostics.WriteExceptionReport(
                "Xaml.UnhandledException",
                e.Exception,
                "JsError=" + (jsError ?? "<none>"));

            var report = CrashDiagnostics.BuildErrorReport(e.Exception, jsError);
            CrashDiagnostics.WriteToTraceLog(report);
            var _ = CrashDiagnostics.ShowCrashDialogAsync(
                e.Message ?? "Unhandled exception", report);
        }

        // The V8 runtime pump (JS timers + microtask/promise continuations) must NOT run *inside*
        // CompositionTarget.Rendering: that callback executes within XAML's render walk, and the JS it
        // pumps frequently mutates the live XAML tree (e.g. setting Image.Source when an async image
        // load completes, or layout-invalidating writes from JS-driven animations). Mutating the tree
        // during the render walk re-enters the XAML core illegally and trips its re-entrancy guard,
        // which RoFailFastWithErrorContext's with E_UNEXPECTED (0x8000FFFF): a stowed exception
        // (0xC000027B) that faults in Microsoft.UI.Xaml.dll and bypasses every managed/native handler
        // (so it leaves no crash/panic log).
        //
        // Pump cadence comes from two sources, both routed through the guarded SchedulePump():
        //   1. CompositionTarget.Rendering — fires at the display's true refresh rate (120/144/240Hz,
        //      NOT capped at 60) while the compositor is producing frames, so JS-driven animations stay
        //      smooth on high-refresh displays.
        //   2. A low-frequency DispatcherQueueTimer heartbeat — keeps timers/promise continuations
        //      running even when Rendering stops firing (e.g. the window is minimised or fully occluded,
        //      so the compositor idles and stops raising Rendering). It stays quiet while frames arrive:
        //      a pump between frames would also run requestAnimationFrame callbacks off the vsync.
        // Either way the actual pump runs as an ordinary dispatcher work item OUTSIDE the render walk,
        // where mutating the tree is legal. _pumpQueued keeps at most one pump in flight, so the two
        // sources never double-pump and work items can't pile up. Pump state fields are touched only
        // on the UI thread; shutdown coordination uses _shutdownRequested atomically.
        private DispatcherQueueTimer _pumpHeartbeat;
        private bool _pumpQueued;
        private long _lastRenderFrame;

        private void StartPump()
        {
            if (Volatile.Read(ref _shutdownRequested) != 0)
            {
                return;
            }

            CompositionTarget.Rendering -= OnRenderFrame;
            CompositionTarget.Rendering += OnRenderFrame;

            if (_pumpHeartbeat == null && _dispatcherQueue != null)
            {
                _pumpHeartbeat = _dispatcherQueue.CreateTimer();
                _pumpHeartbeat.Interval = TimeSpan.FromMilliseconds(100);
                _pumpHeartbeat.IsRepeating = true;
                _pumpHeartbeat.Tick += OnPumpHeartbeat;
                _pumpHeartbeat.Start();
            }
        }

        private void StopPump()
        {
            CompositionTarget.Rendering -= OnRenderFrame;
            if (_pumpHeartbeat != null)
            {
                _pumpHeartbeat.Stop();
                _pumpHeartbeat.Tick -= OnPumpHeartbeat;
                _pumpHeartbeat = null;
            }
        }

        // Inside XAML's render walk — only schedule; never pump or touch the tree here.
        private void OnRenderFrame(object sender, object e)
        {
            _lastRenderFrame = Environment.TickCount64;
            SchedulePump();
        }

        private void OnPumpHeartbeat(DispatcherQueueTimer sender, object args)
        {
            if (Environment.TickCount64 - _lastRenderFrame < 100)
            {
                return;
            }
            SchedulePump();
        }

        private void SchedulePump()
        {
            if (_pumpQueued || Volatile.Read(ref _shutdownRequested) != 0)
            {
                return;
            }

            var dispatcherQueue = _dispatcherQueue;
            if (dispatcherQueue == null)
            {
                return;
            }

            _pumpQueued = true;
            if (!dispatcherQueue.TryEnqueue(() =>
            {
                _pumpQueued = false;
                if (Volatile.Read(ref _shutdownRequested) != 0)
                {
                    return;
                }
                _runtimeHost.PumpTimers();
#if DEBUG
                if (Volatile.Read(ref _shutdownRequested) != 0)
                {
                    return;
                }
                _runtimeHost.PumpDevtools();
#endif
            }))
            {
                _pumpQueued = false;
            }
        }
    }
}

namespace NativeScriptHost
{
    public static class AppHost
    {
        public static bool ExitSupported => global::__PROJECT_NAME__.App.Instance?.ExitSupported ?? false;

        public static void RequestShutdown() => global::__PROJECT_NAME__.App.Instance?.RequestShutdown();
    }
}
