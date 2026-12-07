#if DEBUG
using System;
using System.Diagnostics;
using System.IO;
using System.Text.Json;
using System.Threading;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;

namespace __PROJECT_NAME__
{
    /// Debug builds only: ends the app when the `ns run` session that launched it ends, including
    /// when the CLI is killed and never gets to stop the app itself.
    ///
    /// Before every launch the CLI writes {"pid": <its PID>, "startTime": <its start time, Unix ms>}
    /// to the ns-dev-session marker in LocalState, and deletes the marker when it stops the app. No
    /// marker, a PID that is no longer running, or a process whose start time doesn't match (the PID
    /// was reused) leaves the app running as it would without the CLI.
    internal static class DevSessionWatchdog
    {
        private const string Marker = "ns-dev-session";

        // The CLI's start time is an estimate when it couldn't read the exact one. A reused PID
        // can't come this close: the CLI had already run far longer than this when it wrote the
        // marker, and a PID is only reused after its process has exited.
        private const long StartTimeToleranceMs = 2000;

        // How long the app gets to shut down normally before the process is ended.
        private const int ExitGraceMs = 3000;

        private static Process _session;

        public static void Start(DispatcherQueue dispatcherQueue)
        {
            if (_session != null) return;
            var session = OpenSession();
            if (session == null) return;
            _session = session;

            var watcher = new Thread(() => WaitAndExit(session, dispatcherQueue))
            {
                IsBackground = true,
                Name = "NativeScript dev session watchdog",
            };
            watcher.Start();
        }

        private static Process OpenSession()
        {
            try
            {
                var markerPath = Path.Combine(RuntimeHost.LocalFolderPath, Marker);
                if (!File.Exists(markerPath)) return null;

                using var doc = JsonDocument.Parse(File.ReadAllText(markerPath));
                var root = doc.RootElement;
                if (!root.TryGetProperty("pid", out var pidElement) || !pidElement.TryGetInt32(out var pid) ||
                    !root.TryGetProperty("startTime", out var startElement) || !startElement.TryGetInt64(out var startTime))
                {
                    return null;
                }

                Process process;
                try { process = Process.GetProcessById(pid); }
                catch (ArgumentException) { return null; } // not running

                try
                {
                    var actualStart = new DateTimeOffset(process.StartTime.ToUniversalTime()).ToUnixTimeMilliseconds();
                    if (Math.Abs(actualStart - startTime) > StartTimeToleranceMs)
                    {
                        process.Dispose();
                        return null;
                    }
                    // Opens the handle WaitForExit uses while the process is known to be the CLI.
                    if (process.HasExited)
                    {
                        process.Dispose();
                        return null;
                    }
                }
                catch
                {
                    process.Dispose();
                    return null;
                }

                Debug.WriteLine($"[NativeScript] Exits with the dev session (PID {pid}).");
                return process;
            }
            catch (Exception ex)
            {
                Debug.WriteLine($"[NativeScript] Dev session marker ignored: {ex.Message}");
                return null;
            }
        }

        private static void WaitAndExit(Process session, DispatcherQueue dispatcherQueue)
        {
            try { session.WaitForExit(); }
            catch { return; }

            Debug.WriteLine("[NativeScript] Dev session ended, exiting.");
            var queued = dispatcherQueue != null && dispatcherQueue.TryEnqueue(() =>
            {
                try { Application.Current?.Exit(); }
                catch { }
            });

            // Application.Exit() does nothing while no window is activated (microsoft-ui-xaml#5931),
            // and the UI thread may be stuck, so the process is ended if it is still here.
            if (queued) Thread.Sleep(ExitGraceMs);
            Environment.Exit(0);
        }
    }
}
#endif
