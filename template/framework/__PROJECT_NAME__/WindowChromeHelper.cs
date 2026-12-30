using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using Microsoft.UI;
using Microsoft.UI.Input;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Windows.Foundation;
using Windows.Graphics;
using WinRT;
using WinRT.Interop;

namespace NativeScriptHost
{
    public static class WindowChrome
    {
        private const int RPC_E_WRONG_THREAD = unchecked((int)0x8001010E);
        private static readonly UIntPtr SubclassId = new UIntPtr(0x4E535743); // "NSWC"

        private static readonly WindowChromeNative.SubclassProcDelegate SharedSubclassProc = WindowSubclassProc;

        private sealed class WindowChromeState
        {
            public readonly IntPtr Hwnd;
            public readonly Window Window;
            public readonly AppWindow AppWindow;
            public readonly TypedEventHandler<AppWindow, object> DestroyingHandler;
            public readonly TypedEventHandler<XamlRoot, XamlRootChangedEventArgs> XamlRootChangedHandler;

            public bool SubclassInstalled;
            public bool DestroyingHooked;
            public XamlRoot WatchedXamlRoot;
            public DragRegions DragRegions = DragRegions.Empty;
            public uint LastAppliedDpi;
            public SizeConstraints Constraints = SizeConstraints.Empty;

            public bool IsIdle => DragRegions.IsEmpty && Constraints.IsEmpty;

            public WindowChromeState(IntPtr hwnd, Window window, AppWindow appWindow)
            {
                Hwnd = hwnd;
                Window = window;
                AppWindow = appWindow;
                DestroyingHandler = (_, _) => CleanupState(Hwnd);
                XamlRootChangedHandler = (_, _) => OnStateXamlRootChanged(this);
            }
        }

        private static readonly object StatesLock = new();
        private static readonly Dictionary<IntPtr, WindowChromeState> States = new();

        public static double GetWindowScale(object window)
        {
            var resolved = TryResolveWindow(window);
            if (resolved == null)
            {
                return 1.0;
            }

            try
            {
                var hwnd = WindowNative.GetWindowHandle(resolved);
                if (hwnd != IntPtr.Zero)
                {
                    var dpi = WindowChromeNative.GetDpiForWindow(hwnd);
                    if (dpi > 0)
                    {
                        return dpi / 96.0;
                    }
                }
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("GetWindowScale(GetDpiForWindow)", ex);
            }

            try
            {
                var xamlScale = resolved.Content?.XamlRoot?.RasterizationScale ?? 0;
                if (xamlScale > 0)
                {
                    return xamlScale;
                }
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("GetWindowScale(XamlRoot)", ex);
            }

            return 1.0;
        }

        public static bool SetWindowIcon(object window, string iconPath)
        {
            if (!TryGetWindowContext(window, out _, out _, out var appWindow))
            {
                return false;
            }

            try
            {
                var fullPath = ResolveIconPath(iconPath);
                if (fullPath == null || !File.Exists(fullPath) || !IsValidIconFile(fullPath))
                {
                    return false;
                }

                appWindow.SetIcon(fullPath);
                return true;
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("SetWindowIcon", ex);
                return false;
            }
        }

        public static bool SetCustomTitleBar(object window, bool extend) =>
            SetCustomTitleBar(window, extend, 0);

        public static bool SetCustomTitleBar(object window, bool extend, int heightOption)
        {
            if (!TryGetWindowContext(window, out var resolved, out var hwnd, out var appWindow))
            {
                return false;
            }

            try
            {
                if (!AppWindowTitleBar.IsCustomizationSupported())
                {
                    return false;
                }

                var titleBar = appWindow.TitleBar;
                if (titleBar == null)
                {
                    return false;
                }

                if (extend)
                {
                    TitleBarHeightOption? option = heightOption switch
                    {
                        0 => TitleBarHeightOption.Standard,
                        1 => TitleBarHeightOption.Tall,
                        2 => TitleBarHeightOption.Collapsed,
                        _ => null,
                    };

                    if (!option.HasValue)
                    {
                        return false;
                    }

                    bool prevExtended = titleBar.ExtendsContentIntoTitleBar;
                    titleBar.ExtendsContentIntoTitleBar = true;
                    try
                    {
                        titleBar.PreferredHeightOption = option.Value;
                    }
                    catch (Exception ex) when (!IsWrongThread(ex))
                    {
                        try
                        {
                            titleBar.ExtendsContentIntoTitleBar = prevExtended;
                        }
                        catch (Exception rollbackEx) when (!IsWrongThread(rollbackEx))
                        {
                            LogDebug("SetCustomTitleBar(rollback)", rollbackEx);
                        }

                        LogDebug("SetCustomTitleBar(PreferredHeightOption)", ex);
                        return false;
                    }

                    return true;
                }

                // WinUI 3 throws E_INVALIDARG if ExtendsContentIntoTitleBar is flipped to false
                // while PreferredHeightOption is Collapsed, and throws 0x8007139F if
                // PreferredHeightOption is written while ExtendsContentIntoTitleBar is already false.
                if (titleBar.ExtendsContentIntoTitleBar)
                {
                    titleBar.PreferredHeightOption = TitleBarHeightOption.Standard;
                    titleBar.ExtendsContentIntoTitleBar = false;
                }

                // Keep Window.ExtendsContentIntoTitleBar in sync so a subsequent assignment to true
                // is not treated as a no-op by WinUI 3.
                try
                {
                    if (resolved.ExtendsContentIntoTitleBar)
                    {
                        resolved.ExtendsContentIntoTitleBar = false;
                    }
                }
                catch (Exception ex) when (!IsWrongThread(ex))
                {
                    LogDebug("SetCustomTitleBar(Window.ExtendsContentIntoTitleBar)", ex);
                }

                WindowChromeState existing = null;
                var previous = DragRegions.Empty;
                lock (StatesLock)
                {
                    if (States.TryGetValue(hwnd, out existing))
                    {
                        previous = existing.DragRegions;
                        existing.DragRegions = DragRegions.Empty;
                        existing.LastAppliedDpi = 0;
                    }
                }

                if (existing != null)
                {
                    DetachXamlRootWatcher(existing);
                    CleanupIfIdle(existing);
                }

                try
                {
                    ApplyRegions(appWindow, previous, DragRegions.Empty, 1);
                }
                catch (Exception ex) when (!IsWrongThread(ex))
                {
                    LogDebug("SetCustomTitleBar(ClearRegions)", ex);
                }

                try
                {
                    titleBar.ResetToDefault();
                }
                catch (Exception ex) when (!IsWrongThread(ex))
                {
                    LogDebug("SetCustomTitleBar(ResetToDefault)", ex);
                }

                return true;
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("SetCustomTitleBar", ex);
                return false;
            }
        }

        public static bool SetDragRegions(
            object window,
            int[] dragXywh,
            int[] passthroughXywh,
            int[] maximizeXywh)
        {
            if (!DragRegions.TryParse(dragXywh, passthroughXywh, maximizeXywh, out var regions))
            {
                return false;
            }

            if (!TryGetWindowContext(window, out var resolved, out var hwnd, out var appWindow))
            {
                return false;
            }

            try
            {
                var previous = DragRegions.Empty;
                lock (StatesLock)
                {
                    if (States.TryGetValue(hwnd, out var current))
                    {
                        previous = current.DragRegions;
                    }
                }

                if (regions.IsEmpty)
                {
                    ApplyRegions(appWindow, previous, regions, 1);

                    WindowChromeState existing = null;
                    lock (StatesLock)
                    {
                        if (States.TryGetValue(hwnd, out existing))
                        {
                            existing.DragRegions = DragRegions.Empty;
                            existing.LastAppliedDpi = 0;
                        }
                    }

                    if (existing != null)
                    {
                        DetachXamlRootWatcher(existing);
                        CleanupIfIdle(existing);
                    }

                    return true;
                }

                if (!WindowChromeNative.IsWindow(hwnd))
                {
                    return false;
                }

                var dpi = WindowChromeNative.GetDpiForWindow(hwnd);
                var scale = dpi > 0 ? dpi / 96.0 : GetWindowScale(resolved);
                ApplyRegions(appWindow, previous, regions, scale);

                if (!TryGetOrCreateState(hwnd, resolved, appWindow, out var state))
                {
                    return false;
                }

                lock (StatesLock)
                {
                    state.DragRegions = regions;
                    state.LastAppliedDpi = dpi;
                }

                AttachXamlRootWatcher(state);
                return true;
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("SetDragRegions", ex);
                return false;
            }
        }

        public static bool SetMinMaxSize(
            object window,
            int minWidthDip,
            int minHeightDip,
            int maxWidthDip,
            int maxHeightDip)
        {
            if (!SizeConstraints.TryCreate(minWidthDip, minHeightDip, maxWidthDip, maxHeightDip, out var constraints))
            {
                return false;
            }

            if (!TryGetWindowContext(window, out var resolved, out var hwnd, out var appWindow))
            {
                return false;
            }

            try
            {
                if (constraints.IsEmpty)
                {
                    WindowChromeState existing = null;
                    lock (StatesLock)
                    {
                        if (States.TryGetValue(hwnd, out existing))
                        {
                            existing.Constraints = SizeConstraints.Empty;
                        }
                    }

                    if (existing != null)
                    {
                        CleanupIfIdle(existing);
                    }

                    return true;
                }

                if (!TryGetOrCreateState(hwnd, resolved, appWindow, out var state))
                {
                    return false;
                }

                SizeConstraints previousConstraints;
                lock (StatesLock)
                {
                    previousConstraints = state.Constraints;
                    state.Constraints = constraints;
                }

                try
                {
                    if (appWindow.Presenter is OverlappedPresenter presenter &&
                        presenter.State == OverlappedPresenterState.Restored)
                    {
                        var scale = WindowChromeNative.GetScaleForHwnd(hwnd);
                        var current = appWindow.Size;
                        var clamped = constraints.ClampSize(current, scale);
                        if (clamped.Width != current.Width || clamped.Height != current.Height)
                        {
                            appWindow.Resize(clamped);
                        }
                    }
                }
                catch
                {
                    lock (StatesLock)
                    {
                        state.Constraints = previousConstraints;
                    }

                    CleanupIfIdle(state);
                    throw;
                }

                return true;
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("SetMinMaxSize", ex);
                return false;
            }
        }

        private static bool IsWrongThread(Exception ex) =>
            (ex is COMException && ex.HResult == RPC_E_WRONG_THREAD) ||
            (ex.InnerException != null && IsWrongThread(ex.InnerException));

        private static void LogDebug(string context, Exception ex) =>
            Debug.WriteLine($"[NativeScript WindowChrome] {context}: {ex.Message}");

        private static string ResolveIconPath(string iconPath)
        {
            if (string.IsNullOrWhiteSpace(iconPath))
            {
                return null;
            }

            if (Path.IsPathFullyQualified(iconPath))
            {
                return Path.GetFullPath(iconPath);
            }

            var relative = iconPath.TrimStart('\\', '/');
            if (string.IsNullOrWhiteSpace(relative))
            {
                return null;
            }

            return Path.GetFullPath(relative, AppContext.BaseDirectory);
        }

        private static bool IsValidIconFile(string fullPath)
        {
            var hIcon = WindowChromeNative.LoadImageW(
                IntPtr.Zero,
                fullPath,
                WindowChromeNative.IMAGE_ICON,
                0,
                0,
                WindowChromeNative.LR_LOADFROMFILE | WindowChromeNative.LR_DEFAULTSIZE);
            if (hIcon == IntPtr.Zero)
            {
                return false;
            }

            WindowChromeNative.DestroyIcon(hIcon);
            return true;
        }

        private static Window TryResolveWindow(object target)
        {
            if (target == null)
            {
                return null;
            }

            if (target is Window win)
            {
                return win;
            }

            if (Marshal.IsComObject(target))
            {
                IntPtr ptr = IntPtr.Zero;
                try
                {
                    ptr = Marshal.GetIUnknownForObject(target);
                    return MarshalInspectable<Window>.FromAbi(ptr);
                }
                catch (Exception ex) when (!IsWrongThread(ex))
                {
                    LogDebug("TryResolveWindow", ex);
                    return null;
                }
                finally
                {
                    if (ptr != IntPtr.Zero)
                    {
                        Marshal.Release(ptr);
                    }
                }
            }

            return null;
        }

        private static bool TryGetWindowContext(object target, out Window window, out IntPtr hwnd, out AppWindow appWindow)
        {
            window = TryResolveWindow(target);
            hwnd = IntPtr.Zero;
            appWindow = null;
            if (window == null)
            {
                return false;
            }

            try
            {
                hwnd = WindowNative.GetWindowHandle(window);
                if (hwnd == IntPtr.Zero)
                {
                    return false;
                }

                appWindow = window.AppWindow ?? AppWindow.GetFromWindowId(Win32Interop.GetWindowIdFromWindow(hwnd));
                return appWindow != null;
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("TryGetWindowContext", ex);
                window = null;
                hwnd = IntPtr.Zero;
                appWindow = null;
                return false;
            }
        }

        // The system sets a Maximize region for its own button, which Snap layouts need, so that
        // region is only touched when the caller gives one or gave one before.
        private static void ApplyRegions(AppWindow appWindow, DragRegions previous, DragRegions regions, double scale)
        {
            var ncp = InputNonClientPointerSource.GetForWindowId(appWindow.Id);
            ApplyRegion(ncp, NonClientRegionKind.Caption, WindowChromeNative.ScaleRects(regions.Caption, scale));
            ApplyRegion(ncp, NonClientRegionKind.Passthrough, WindowChromeNative.ScaleRects(regions.Passthrough, scale));
            if (regions.Maximize.Length > 0 || previous.Maximize.Length > 0)
            {
                ApplyRegion(ncp, NonClientRegionKind.Maximize, WindowChromeNative.ScaleRects(regions.Maximize, scale));
            }
        }

        private static void ApplyRegion(InputNonClientPointerSource ncp, NonClientRegionKind kind, RectInt32[] rects)
        {
            if (rects.Length > 0)
            {
                ncp.SetRegionRects(kind, rects);
            }
            else
            {
                ncp.ClearRegionRects(kind);
            }
        }

        private static bool TryGetOrCreateState(
            IntPtr hwnd,
            Window window,
            AppWindow appWindow,
            out WindowChromeState state)
        {
            if (!WindowChromeNative.IsWindow(hwnd))
            {
                state = null;
                return false;
            }

            bool created = false;
            lock (StatesLock)
            {
                if (!States.TryGetValue(hwnd, out state))
                {
                    state = new WindowChromeState(hwnd, window, appWindow);
                    States[hwnd] = state;
                    created = true;
                }
            }

            if (!state.SubclassInstalled)
            {
                if (!WindowChromeNative.SetWindowSubclass(hwnd, SharedSubclassProc, SubclassId, IntPtr.Zero))
                {
                    if (created)
                    {
                        CleanupState(hwnd);
                    }
                    state = null;
                    return false;
                }
                state.SubclassInstalled = true;
            }

            if (!state.DestroyingHooked)
            {
                appWindow.Destroying += state.DestroyingHandler;
                state.DestroyingHooked = true;
            }

            return true;
        }

        private static void AttachXamlRootWatcher(WindowChromeState state)
        {
            try
            {
                var xamlRoot = state.Window.Content?.XamlRoot;
                if (xamlRoot == null || ReferenceEquals(state.WatchedXamlRoot, xamlRoot))
                {
                    return;
                }

                DetachXamlRootWatcher(state);
                state.WatchedXamlRoot = xamlRoot;
                xamlRoot.Changed += state.XamlRootChangedHandler;
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("AttachXamlRootWatcher", ex);
            }
        }

        private static void DetachXamlRootWatcher(WindowChromeState state)
        {
            var previous = state.WatchedXamlRoot;
            if (previous == null)
            {
                return;
            }

            state.WatchedXamlRoot = null;
            try
            {
                previous.Changed -= state.XamlRootChangedHandler;
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("DetachXamlRootWatcher", ex);
            }
        }

        private static void OnStateXamlRootChanged(WindowChromeState state)
        {
            DragRegions regions;
            uint lastDpi;
            lock (StatesLock)
            {
                if (!States.TryGetValue(state.Hwnd, out var current) || !ReferenceEquals(current, state))
                {
                    return;
                }

                regions = state.DragRegions;
                lastDpi = state.LastAppliedDpi;
            }

            if (regions.IsEmpty)
            {
                return;
            }

            try
            {
                var dpi = WindowChromeNative.GetDpiForWindow(state.Hwnd);
                if (dpi > 0 && dpi != lastDpi)
                {
                    ApplyRegions(state.AppWindow, regions, regions, dpi / 96.0);
                    lock (StatesLock)
                    {
                        state.LastAppliedDpi = dpi;
                    }
                }
            }
            catch (Exception ex) when (!IsWrongThread(ex))
            {
                LogDebug("OnStateXamlRootChanged", ex);
            }
        }

        private static void CleanupIfIdle(WindowChromeState state)
        {
            bool idle;
            lock (StatesLock)
            {
                idle = States.TryGetValue(state.Hwnd, out var current) &&
                       ReferenceEquals(current, state) &&
                       state.IsIdle;
            }

            if (idle)
            {
                CleanupState(state.Hwnd);
            }
        }

        private static void CleanupState(IntPtr hwnd)
        {
            if (hwnd == IntPtr.Zero)
            {
                return;
            }

            WindowChromeState state;
            lock (StatesLock)
            {
                if (!States.TryGetValue(hwnd, out state))
                {
                    return;
                }
                States.Remove(hwnd);
            }

            if (state.DestroyingHooked)
            {
                state.DestroyingHooked = false;
                try
                {
                    state.AppWindow.Destroying -= state.DestroyingHandler;
                }
                catch (Exception ex) when (!IsWrongThread(ex))
                {
                    LogDebug("CleanupState(Destroying)", ex);
                }
            }

            DetachXamlRootWatcher(state);

            if (state.SubclassInstalled)
            {
                state.SubclassInstalled = false;
                try
                {
                    WindowChromeNative.RemoveWindowSubclass(hwnd, SharedSubclassProc, SubclassId);
                }
                catch (Exception ex) when (!IsWrongThread(ex))
                {
                    LogDebug("CleanupState(RemoveWindowSubclass)", ex);
                }
            }
        }

        private static IntPtr WindowSubclassProc(
            IntPtr hWnd,
            uint uMsg,
            IntPtr wParam,
            IntPtr lParam,
            UIntPtr uIdSubclass,
            IntPtr dwRefData)
        {
            switch (uMsg)
            {
                case WindowChromeNative.WM_NCDESTROY:
                    CleanupState(hWnd);
                    return WindowChromeNative.DefSubclassProc(hWnd, uMsg, wParam, lParam);

                case WindowChromeNative.WM_GETMINMAXINFO:
                {
                    WindowChromeNative.DefSubclassProc(hWnd, uMsg, wParam, lParam);
                    if (lParam == IntPtr.Zero)
                    {
                        return IntPtr.Zero;
                    }

                    SizeConstraints constraints;
                    lock (StatesLock)
                    {
                        constraints = States.TryGetValue(hWnd, out var state)
                            ? state.Constraints
                            : SizeConstraints.Empty;
                    }

                    if (!constraints.IsEmpty)
                    {
                        try
                        {
                            var scale = WindowChromeNative.GetScaleForHwnd(hWnd);
                            var mmi = Marshal.PtrToStructure<WindowChromeNative.MINMAXINFO>(lParam);
                            constraints.ApplyToMinMaxInfo(ref mmi, scale);
                            Marshal.StructureToPtr(mmi, lParam, fDeleteOld: false);
                        }
                        catch (Exception ex) when (!IsWrongThread(ex))
                        {
                            LogDebug("WM_GETMINMAXINFO", ex);
                        }
                    }

                    return IntPtr.Zero;
                }

                case WindowChromeNative.WM_DPICHANGED:
                {
                    var result = WindowChromeNative.DefSubclassProc(hWnd, uMsg, wParam, lParam);
                    WindowChromeState state;
                    DragRegions regions;
                    lock (StatesLock)
                    {
                        if (!States.TryGetValue(hWnd, out state))
                        {
                            return result;
                        }
                        regions = state.DragRegions;
                    }

                    if (!regions.IsEmpty)
                    {
                        try
                        {
                            var dpi = WindowChromeNative.GetDpiForWindow(hWnd);
                            var scale = dpi > 0 ? dpi / 96.0 : 1.0;
                            ApplyRegions(state.AppWindow, regions, regions, scale);
                            if (dpi > 0)
                            {
                                lock (StatesLock)
                                {
                                    state.LastAppliedDpi = dpi;
                                }
                            }
                        }
                        catch (Exception ex) when (!IsWrongThread(ex))
                        {
                            LogDebug("WM_DPICHANGED", ex);
                        }
                    }

                    return result;
                }

                default:
                    return WindowChromeNative.DefSubclassProc(hWnd, uMsg, wParam, lParam);
            }
        }
    }
}
