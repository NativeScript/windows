using System;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
#if DEBUG
using System.Runtime.InteropServices;
using WinRT.Interop;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;
using Windows.UI.Popups;
#endif

namespace __PROJECT_NAME__
{
    internal static class CrashDiagnostics
    {
        private static readonly object _logLock = new object();
        private static readonly UTF8Encoding Utf8NoBom = new UTF8Encoding(encoderShouldEmitUTF8Identifier: false);
        private static int _installed;
#if DEBUG
        private static int _dialogOpen;

        [DllImport("user32.dll")]
        private static extern IntPtr GetActiveWindow();

        [DllImport("user32.dll")]
        private static extern IntPtr GetForegroundWindow();

        [DllImport("user32.dll")]
        private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);

        [DllImport("user32.dll")]
        private static extern bool IsWindowVisible(IntPtr hWnd);

        [DllImport("kernel32.dll")]
        private static extern uint GetCurrentThreadId();
#endif

        public static void InstallGlobalHandlers()
        {
            if (Interlocked.Exchange(ref _installed, 1) != 0) return;

            AppDomain.CurrentDomain.UnhandledException += (_, args) =>
            {
                var ex = args.ExceptionObject as Exception;
                WriteExceptionReport("AppDomain.UnhandledException", ex, "IsTerminating=" + args.IsTerminating);
            };

            TaskScheduler.UnobservedTaskException += (_, args) =>
            {
                // Always mark the exception as observed to prevent the finalizer
                // from rethrowing it on the finalizer thread.
                try { args.SetObserved(); } catch { }

                // Log the exception but never allow logging failures to propagate
                // (this handler runs on the finalizer thread in some cases).
                try
                {
                    WriteExceptionReport("TaskScheduler.UnobservedTaskException", args.Exception, null);
                }
                catch (Exception logEx)
                {
                    try { WriteToTraceLog("[CrashDiagnostics] Failed to write unobserved exception: " + logEx); } catch { }
                }
            };
        }

        public static void WriteExceptionReport(string source, Exception ex, string details)
        {
            var sb = new StringBuilder();
            sb.AppendLine("============================================================");
            sb.AppendLine("Timestamp: " + DateTimeOffset.UtcNow.ToString("o"));
            sb.AppendLine("Source: " + source);
            if (!string.IsNullOrWhiteSpace(details)) sb.AppendLine("Details: " + details);
            if (ex != null) { sb.AppendLine("Exception:"); sb.AppendLine(ex.ToString()); }
            else sb.AppendLine("Exception: <null>");
            sb.AppendLine("Managed stack snapshot:");
            sb.AppendLine(Environment.StackTrace);
            sb.AppendLine();
            AppendToLog(sb.ToString());
        }

        public static void WriteMessage(string source, string message)
        {
            var sb = new StringBuilder();
            sb.AppendLine("============================================================");
            sb.AppendLine("Timestamp: " + DateTimeOffset.UtcNow.ToString("o"));
            sb.AppendLine("Source: " + source);
            sb.AppendLine("Message: " + message);
            sb.AppendLine();
            AppendToLog(sb.ToString());
        }

        public static string BuildErrorReport(Exception ex, string jsError = null, string extraDetails = null)
        {
            var sb = new StringBuilder();

            if (!string.IsNullOrWhiteSpace(jsError))
            {
                sb.AppendLine("── JavaScript Error ──────────────────────────────────────");
                sb.AppendLine(jsError.Trim());
                sb.AppendLine();
            }

            if (ex != null)
            {
                sb.AppendLine("── Native Exception ──────────────────────────────────────");
                sb.AppendLine(ex.GetType().Name + ": " + ex.Message);
                if (ex.StackTrace != null) sb.AppendLine(ex.StackTrace);
                var inner = ex.InnerException;
                while (inner != null)
                {
                    sb.AppendLine("Caused by: " + inner.GetType().Name + ": " + inner.Message);
                    if (inner.StackTrace != null) sb.AppendLine(inner.StackTrace);
                    inner = inner.InnerException;
                }
                sb.AppendLine();
            }

            // Include panic log from previous or current run
            try
            {
                var panicLog = Path.Combine(RuntimeHost.LocalFolderPath, "nativescript-panic.log");
                if (File.Exists(panicLog))
                {
                    var content = File.ReadAllText(panicLog, Encoding.UTF8).Trim();
                    if (!string.IsNullOrEmpty(content))
                    {
                        sb.AppendLine("── Rust Panic Log ────────────────────────────────────────");
                        sb.AppendLine(content);
                        sb.AppendLine();
                    }
                }
            }
            catch { }

            if (!string.IsNullOrWhiteSpace(extraDetails))
            {
                sb.AppendLine("── Additional Info ───────────────────────────────────────");
                sb.AppendLine(extraDetails);
                sb.AppendLine();
            }

            sb.AppendLine("──────────────────────────────────────────────────────────");
            sb.AppendLine("Timestamp: " + DateTimeOffset.UtcNow.ToString("o"));

            return sb.ToString();
        }

        public static string ConsumePreviousPanicLog()
        {
            try
            {
                var panicLogPath = Path.Combine(RuntimeHost.LocalFolderPath, "nativescript-panic.log");
                if (!File.Exists(panicLogPath)) return null;
                var content = File.ReadAllText(panicLogPath, Encoding.UTF8).Trim();
                File.Delete(panicLogPath);
                return string.IsNullOrEmpty(content) ? null : content;
            }
            catch
            {
                return null;
            }
        }

        public static string RecordErrorReport(string source, Exception ex, string jsError = null, string extraDetails = null)
        {
            var details = string.IsNullOrWhiteSpace(source)
                ? extraDetails
                : string.IsNullOrWhiteSpace(extraDetails)
                    ? "Source: " + source
                    : "Source: " + source + Environment.NewLine + extraDetails;
            var report = BuildErrorReport(ex, jsError, details);
            AppendToLog(report);
            WriteToTraceLog(report);
            return report;
        }

        public static string CrashLogPath()
        {
            try { return Path.Combine(RuntimeHost.LocalFolderPath, "nativescript-crash.log"); }
            catch { return null; }
        }

        /// Parses the first "path:line:col" source location from a JS stack trace.
        /// Returns null if none found. Handles Windows drive-letter paths (C:\...).
        public static (string file, int line, int col)? TryExtractSourceLocation(string errorReport)
        {
            if (string.IsNullOrEmpty(errorReport)) return null;

            // Match the contents of the first (path:line:col) group in the stack trace.
            var m = Regex.Match(errorReport, @"\(([^)]+)\)");
            if (!m.Success) return null;

            var inner = m.Groups[1].Value; // e.g. "C:\app\bundle.js:42:13"

            // Parse col from the right (last :digits).
            var lastColon = inner.LastIndexOf(':');
            if (lastColon < 0 || !int.TryParse(inner.Substring(lastColon + 1), out int col)) return null;
            inner = inner.Substring(0, lastColon);

            // Parse line from the right (second-to-last :digits).
            lastColon = inner.LastIndexOf(':');
            if (lastColon < 0 || !int.TryParse(inner.Substring(lastColon + 1), out int line)) return null;
            var file = inner.Substring(0, lastColon);

            return string.IsNullOrEmpty(file) ? null : (file, line, col);
        }

        public static Task ShowCrashDialogAsync(string heading, string errorReport)
        {
#if DEBUG
            if (string.IsNullOrEmpty(errorReport))
            {
                return Task.CompletedTask;
            }

            return ShowDebugCrashDialogAsync(heading, errorReport, CrashLogPath());
#else
            return Task.CompletedTask;
#endif
        }

#if DEBUG
        private static IntPtr ResolveDialogOwnerHwnd()
        {
            var active = GetActiveWindow();
            if (active != IntPtr.Zero && IsWindowVisible(active))
            {
                return active;
            }

            var foreground = GetForegroundWindow();
            if (foreground != IntPtr.Zero && IsWindowVisible(foreground))
            {
                var fgThread = GetWindowThreadProcessId(foreground, out var pid);
                if (pid == (uint)Environment.ProcessId && fgThread == GetCurrentThreadId())
                {
                    return foreground;
                }
            }

            try
            {
                var window = App.CurrentWindow;
                if (window != null)
                {
                    return WindowNative.GetWindowHandle(window);
                }
            }
            catch { }

            return IntPtr.Zero;
        }

        private static async Task ShowDebugCrashDialogAsync(string heading, string errorReport, string logPath)
        {
            if (Interlocked.Exchange(ref _dialogOpen, 1) != 0)
            {
                return;
            }

            try
            {
                // Truncate for the dialog (MessageDialog has practical limits).
                const int MaxLen = 800;
                var summary = errorReport.Length > MaxLen
                    ? errorReport.Substring(0, MaxLen) + "\n\n[truncated — see log for full details]"
                    : errorReport;

                if (logPath != null)
                    summary += "\n\nFull log: " + logPath;

                var title = string.IsNullOrWhiteSpace(heading) ? "NativeScript Runtime Error" : heading;
                var dialog = new MessageDialog(summary, title);
                try
                {
                    var hwnd = ResolveDialogOwnerHwnd();
                    if (hwnd != IntPtr.Zero)
                    {
                        InitializeWithWindow.Initialize(dialog, hwnd);
                    }
                }
                catch { }

                // MessageDialog supports at most 3 commands.
                var srcLocation = TryExtractSourceLocation(errorReport);
                if (srcLocation.HasValue)
                {
                    var (srcFile, srcLine, srcCol) = srcLocation.Value;
                    dialog.Commands.Add(new UICommand("Open Source File", async _ =>
                    {
                        try
                        {
                            var normalizedPath = srcFile.Replace('\\', '/');
                            var uriStr = $"file:///{normalizedPath}";
                            if (Uri.TryCreate(uriStr, UriKind.Absolute, out var fileUri))
                                await Launcher.LaunchUriAsync(fileUri,
                                    new LauncherOptions { DisplayApplicationPicker = true });
                        }
                        catch { }
                    }));
                }
                else
                {
                    dialog.Commands.Add(new UICommand("Copy Details", _ =>
                    {
                        try
                        {
                            var dp = new DataPackage();
                            dp.SetText(errorReport);
                            Clipboard.SetContent(dp);
                        }
                        catch { }
                    }));
                }

                dialog.Commands.Add(new UICommand("Restart App", _ =>
                {
                    try
                    {
                        var reason = Microsoft.Windows.AppLifecycle.AppInstance.Restart("crash-restart");
                        if (reason != Windows.ApplicationModel.Core.AppRestartFailureReason.RestartPending)
                        {
                            System.Diagnostics.Debug.WriteLine($"[NativeScript] AppInstance.Restart failed: {reason}");
                        }
                    }
                    catch (Exception ex)
                    {
                        System.Diagnostics.Debug.WriteLine($"[NativeScript] AppInstance.Restart threw: {ex.Message}");
                    }
                }));

                dialog.Commands.Add(new UICommand("Dismiss"));
                dialog.DefaultCommandIndex = 0;
                dialog.CancelCommandIndex = 2;

                await dialog.ShowAsync();
            }
            catch (Exception ex)
            {
                System.Diagnostics.Debug.WriteLine("[NativeScript] Failed to show crash dialog: " + ex.Message);
            }
            finally
            {
                Volatile.Write(ref _dialogOpen, 0);
            }
        }
#endif

        /// <summary>
        /// Appends <paramref name="message"/> to console.log in <see cref="RuntimeHost.LocalFolderPath"/>,
        /// matching where the native runtime writes logs and where the CLI tails them.
        /// </summary>
        public static void WriteToTraceLog(string message)
        {
            if (string.IsNullOrEmpty(message)) return;
            string folder;
            try { folder = RuntimeHost.LocalFolderPath; }
            catch { return; }

            try
            {
                AppendTextLocked(Path.Combine(folder, "console.log"), message);
            }
            catch { }

            try
            {
                var legacyPath = Path.Combine(folder, "ns_trace.log");
                if (File.Exists(legacyPath))
                {
                    AppendTextLocked(legacyPath, message);
                }
            }
            catch { }
        }

        private static void AppendToLog(string content)
        {
            if (string.IsNullOrEmpty(content)) return;
            try
            {
                AppendTextLocked(Path.Combine(RuntimeHost.LocalFolderPath, "nativescript-crash.log"), content);
            }
            catch { }
        }

        private static void AppendTextLocked(string path, string content)
        {
            if (string.IsNullOrEmpty(path) || string.IsNullOrEmpty(content)) return;
            lock (_logLock)
            {
                // Open with ReadWrite|Delete sharing and BOM-less UTF-8 to match the native runtime's
                // open append handle to console.log without triggering ERROR_SHARING_VIOLATION.
                using var stream = new FileStream(
                    path, FileMode.Append, FileAccess.Write, FileShare.ReadWrite | FileShare.Delete);
                using var writer = new StreamWriter(stream, Utf8NoBom);
                writer.Write(content);
            }
        }
    }
}
