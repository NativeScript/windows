using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using Windows.Graphics;

namespace NativeScriptHost
{
    internal static class WindowChromeNative
    {
        internal const uint WM_GETMINMAXINFO = 0x0024;
        internal const uint WM_NCDESTROY = 0x0082;
        internal const uint WM_DPICHANGED = 0x02E0;
        internal const uint IMAGE_ICON = 1;
        internal const uint LR_LOADFROMFILE = 0x0010;
        internal const uint LR_DEFAULTSIZE = 0x0040;

        internal delegate IntPtr SubclassProcDelegate(
            IntPtr hWnd,
            uint uMsg,
            IntPtr wParam,
            IntPtr lParam,
            UIntPtr uIdSubclass,
            IntPtr dwRefData);

        [StructLayout(LayoutKind.Sequential)]
        internal struct POINT
        {
            public int X;
            public int Y;
        }

        [StructLayout(LayoutKind.Sequential)]
        internal struct MINMAXINFO
        {
            public POINT ptReserved;
            public POINT ptMaxSize;
            public POINT ptMaxPosition;
            public POINT ptMinTrackSize;
            public POINT ptMaxTrackSize;
        }

        [DllImport("user32.dll")]
        internal static extern uint GetDpiForWindow(IntPtr hwnd);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool IsWindow(IntPtr hWnd);

        [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        internal static extern IntPtr LoadImageW(
            IntPtr hInst,
            string name,
            uint type,
            int cx,
            int cy,
            uint fuLoad);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool DestroyIcon(IntPtr hIcon);

        [DllImport("comctl32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool SetWindowSubclass(
            IntPtr hWnd,
            SubclassProcDelegate pfnSubclass,
            UIntPtr uIdSubclass,
            IntPtr dwRefData);

        [DllImport("comctl32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool RemoveWindowSubclass(
            IntPtr hWnd,
            SubclassProcDelegate pfnSubclass,
            UIntPtr uIdSubclass);

        [DllImport("comctl32.dll")]
        internal static extern IntPtr DefSubclassProc(
            IntPtr hWnd,
            uint uMsg,
            IntPtr wParam,
            IntPtr lParam);

        internal static double GetScaleForHwnd(IntPtr hwnd)
        {
            var dpi = GetDpiForWindow(hwnd);
            return dpi > 0 ? dpi / 96.0 : 1.0;
        }

        internal static int ScaleDipToPixels(int dip, double scale) =>
            ScaleLongDipToPixels(dip, scale);

        internal static int ScaleLongDipToPixels(long dip, double scale)
        {
            if (dip <= 0)
            {
                return 0;
            }

            var scaled = Math.Round(dip * scale);
            if (scaled <= 0)
            {
                return 0;
            }

            if (scaled >= int.MaxValue)
            {
                return int.MaxValue;
            }

            return (int)scaled;
        }

        internal static RectInt32[] ScaleRects(DipRect[] rects, double scale)
        {
            if (rects == null || rects.Length == 0)
            {
                return Array.Empty<RectInt32>();
            }

            var scaled = new List<RectInt32>(rects.Length);
            for (int i = 0; i < rects.Length; i++)
            {
                var r = rects[i];
                int px = ScaleDipToPixels(r.X, scale);
                int py = ScaleDipToPixels(r.Y, scale);
                int px2 = ScaleLongDipToPixels((long)r.X + r.Width, scale);
                int py2 = ScaleLongDipToPixels((long)r.Y + r.Height, scale);
                int pw = px2 - px;
                int ph = py2 - py;
                if (pw <= 0 || ph <= 0)
                {
                    continue;
                }

                scaled.Add(new RectInt32(px, py, pw, ph));
            }

            return scaled.Count == 0 ? Array.Empty<RectInt32>() : scaled.ToArray();
        }
    }

    internal readonly record struct DipRect(int X, int Y, int Width, int Height);

    internal readonly struct DragRegions
    {
        public static readonly DragRegions Empty = new(
            Array.Empty<DipRect>(),
            Array.Empty<DipRect>(),
            Array.Empty<DipRect>());

        public readonly DipRect[] Caption;
        public readonly DipRect[] Passthrough;
        public readonly DipRect[] Maximize;

        public DragRegions(DipRect[] caption, DipRect[] passthrough, DipRect[] maximize)
        {
            Caption = caption ?? Array.Empty<DipRect>();
            Passthrough = passthrough ?? Array.Empty<DipRect>();
            Maximize = maximize ?? Array.Empty<DipRect>();
        }

        public bool IsEmpty => Caption.Length == 0 && Passthrough.Length == 0 && Maximize.Length == 0;

        public static bool TryParse(
            int[] dragXywh,
            int[] passthroughXywh,
            int[] maximizeXywh,
            out DragRegions regions)
        {
            if (!TryParseRects(dragXywh, out var caption) ||
                !TryParseRects(passthroughXywh, out var passthrough) ||
                !TryParseRects(maximizeXywh, out var maximize))
            {
                regions = Empty;
                return false;
            }

            regions = new DragRegions(caption, passthrough, maximize);
            return true;
        }

        private static bool TryParseRects(int[] xywh, out DipRect[] rects)
        {
            if (xywh == null || xywh.Length == 0)
            {
                rects = Array.Empty<DipRect>();
                return true;
            }

            if ((xywh.Length % 4) != 0)
            {
                rects = Array.Empty<DipRect>();
                return false;
            }

            var list = new List<DipRect>(xywh.Length / 4);
            for (int i = 0; i < xywh.Length; i += 4)
            {
                int x1 = xywh[i];
                int y1 = xywh[i + 1];
                int w = xywh[i + 2];
                int h = xywh[i + 3];
                if (w <= 0 || h <= 0)
                {
                    continue;
                }

                long x2 = (long)x1 + w;
                long y2 = (long)y1 + h;
                if (x2 <= 0 || y2 <= 0)
                {
                    continue;
                }

                if (x1 < 0) x1 = 0;
                if (y1 < 0) y1 = 0;

                int clampedW = (int)Math.Min(x2 - x1, int.MaxValue);
                int clampedH = (int)Math.Min(y2 - y1, int.MaxValue);
                if (clampedW <= 0 || clampedH <= 0)
                {
                    continue;
                }

                list.Add(new DipRect(x1, y1, clampedW, clampedH));
            }

            rects = list.Count == 0 ? Array.Empty<DipRect>() : list.ToArray();
            return true;
        }
    }

    internal readonly record struct SizeConstraints(
        int? MinWidth,
        int? MinHeight,
        int? MaxWidth,
        int? MaxHeight)
    {
        public static readonly SizeConstraints Empty = new(null, null, null, null);

        public bool IsEmpty =>
            !MinWidth.HasValue &&
            !MinHeight.HasValue &&
            !MaxWidth.HasValue &&
            !MaxHeight.HasValue;

        public static bool TryCreate(
            int minWidthDip,
            int minHeightDip,
            int maxWidthDip,
            int maxHeightDip,
            out SizeConstraints constraints)
        {
            if (minWidthDip < 0 || minHeightDip < 0 || maxWidthDip < 0 || maxHeightDip < 0)
            {
                constraints = Empty;
                return false;
            }

            int? minW = minWidthDip > 0 ? minWidthDip : null;
            int? minH = minHeightDip > 0 ? minHeightDip : null;
            int? maxW = maxWidthDip > 0 ? maxWidthDip : null;
            int? maxH = maxHeightDip > 0 ? maxHeightDip : null;

            if (minW.HasValue && maxW.HasValue && minW.Value > maxW.Value)
            {
                constraints = Empty;
                return false;
            }

            if (minH.HasValue && maxH.HasValue && minH.Value > maxH.Value)
            {
                constraints = Empty;
                return false;
            }

            constraints = new SizeConstraints(minW, minH, maxW, maxH);
            return true;
        }

        public SizeInt32 ClampSize(SizeInt32 current, double scale)
        {
            int width = current.Width;
            int height = current.Height;

            if (MinWidth.HasValue)
            {
                width = Math.Max(width, WindowChromeNative.ScaleDipToPixels(MinWidth.Value, scale));
            }

            if (MaxWidth.HasValue)
            {
                int maxPx = WindowChromeNative.ScaleDipToPixels(MaxWidth.Value, scale);
                if (MinWidth.HasValue)
                {
                    maxPx = Math.Max(maxPx, WindowChromeNative.ScaleDipToPixels(MinWidth.Value, scale));
                }
                width = Math.Min(width, maxPx);
            }

            if (MinHeight.HasValue)
            {
                height = Math.Max(height, WindowChromeNative.ScaleDipToPixels(MinHeight.Value, scale));
            }

            if (MaxHeight.HasValue)
            {
                int maxPx = WindowChromeNative.ScaleDipToPixels(MaxHeight.Value, scale);
                if (MinHeight.HasValue)
                {
                    maxPx = Math.Max(maxPx, WindowChromeNative.ScaleDipToPixels(MinHeight.Value, scale));
                }
                height = Math.Min(height, maxPx);
            }

            return new SizeInt32(width, height);
        }

        public void ApplyToMinMaxInfo(ref WindowChromeNative.MINMAXINFO mmi, double scale)
        {
            if (MinWidth.HasValue)
            {
                mmi.ptMinTrackSize.X = WindowChromeNative.ScaleDipToPixels(MinWidth.Value, scale);
            }

            if (MinHeight.HasValue)
            {
                mmi.ptMinTrackSize.Y = WindowChromeNative.ScaleDipToPixels(MinHeight.Value, scale);
            }

            if (MaxWidth.HasValue)
            {
                mmi.ptMaxTrackSize.X = Math.Max(
                    mmi.ptMinTrackSize.X,
                    WindowChromeNative.ScaleDipToPixels(MaxWidth.Value, scale));
            }

            if (MaxHeight.HasValue)
            {
                mmi.ptMaxTrackSize.Y = Math.Max(
                    mmi.ptMinTrackSize.Y,
                    WindowChromeNative.ScaleDipToPixels(MaxHeight.Value, scale));
            }
        }
    }
}
