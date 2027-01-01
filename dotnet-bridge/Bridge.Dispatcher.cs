using System;
using System.Collections.Concurrent;
using System.Linq;
using System.Reflection;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;
using System.Runtime.Loader;
using System.Threading;

namespace NativeScriptBridge;

public static partial class Bridge
{
    // Process-wide WinUI 3 UI-thread DispatcherQueue. Captured once on the UI thread (during
    // Bridge init / RegisterJsCallback or first UI-thread dispatch) and never clobbered by
    // secondary threads that own their own DispatcherQueue.
    private static object? s_uiDispatcherQueue;

    // WeakReference avoids pinning collectible AssemblyLoadContexts; s_dispatcherQueueMissGen
    // skips repeated GetAssemblies() scans while no new assemblies have been loaded.
    private static volatile WeakReference<Type>? s_dispatcherQueueTypeRef;
    private static int s_dispatcherQueueMissGen = -1;

    private sealed record DispatcherQueueAccessor(
        PropertyInfo HasThreadAccess,
        MethodInfo TryEnqueue,
        Type HandlerType);

    private static readonly ConcurrentDictionary<Type, DispatcherQueueAccessor?> s_dispatcherQueueAccessors = new();

    private static Type? ResolveDispatcherQueueType()
    {
        if (s_dispatcherQueueTypeRef?.TryGetTarget(out var cached) == true)
            return cached;

        var gen = Volatile.Read(ref s_assemblyGeneration);
        if (Volatile.Read(ref s_dispatcherQueueMissGen) == gen)
            return null;

        foreach (var asm in AppDomain.CurrentDomain.GetAssemblies())
        {
            Type? dqType;
            try
            {
                dqType = asm.GetType("Microsoft.UI.Dispatching.DispatcherQueue");
            }
            catch
            {
                continue;
            }
            if (dqType != null)
            {
                s_dispatcherQueueTypeRef = new WeakReference<Type>(dqType);
                return dqType;
            }
        }

        Volatile.Write(ref s_dispatcherQueueMissGen, gen);
        return null;
    }

    private static object? TryGetCurrentThreadDispatcherQueue()
    {
        try
        {
            var dqType = ResolveDispatcherQueueType();
            if (dqType == null) return null;

            var getForCurrentThread = dqType.GetMethod(
                "GetForCurrentThread",
                BindingFlags.Public | BindingFlags.Static,
                binder: null,
                types: Type.EmptyTypes,
                modifiers: null);
            return getForCurrentThread?.Invoke(null, null);
        }
        catch
        {
            return null;
        }
    }

    internal static object? TryCaptureUIDispatcherQueue()
    {
        var existing = Volatile.Read(ref s_uiDispatcherQueue);
        if (existing != null) return existing;

        var current = TryGetCurrentThreadDispatcherQueue();
        if (current == null) return null;

        return Interlocked.CompareExchange(ref s_uiDispatcherQueue, current, null) ?? current;
    }

    internal static void SetUIDispatcherQueue(object? queue)
    {
        Volatile.Write(ref s_uiDispatcherQueue, queue);
    }

    internal static void ResetDispatcherQueueForTesting()
    {
        Volatile.Write(ref s_uiDispatcherQueue, null);
        s_dispatcherQueueTypeRef = null;
        Volatile.Write(ref s_dispatcherQueueMissGen, -1);
        s_dispatcherQueueAccessors.Clear();
    }

    private static DispatcherQueueAccessor? GetDispatcherQueueAccessor(Type queueType)
    {
        if (AssemblyLoadContext.GetLoadContext(queueType.Assembly)?.IsCollectible == true)
            return BuildDispatcherQueueAccessor(queueType);

        return s_dispatcherQueueAccessors.GetOrAdd(queueType, static t => BuildDispatcherQueueAccessor(t));
    }

    private static DispatcherQueueAccessor? BuildDispatcherQueueAccessor(Type queueType)
    {
        PropertyInfo? hasAccessProp;
        try
        {
            hasAccessProp = queueType.GetProperty("HasThreadAccess", BindingFlags.Public | BindingFlags.Instance);
            if (hasAccessProp == null
                || !hasAccessProp.CanRead
                || hasAccessProp.PropertyType != typeof(bool)
                || hasAccessProp.GetIndexParameters().Length != 0)
            {
                return null;
            }
        }
        catch
        {
            return null;
        }

        MethodInfo[] methods;
        try
        {
            methods = queueType.GetMethods(BindingFlags.Public | BindingFlags.Instance);
        }
        catch
        {
            return null;
        }

        foreach (var m in methods)
        {
            try
            {
                if (m.Name != "TryEnqueue" || m.IsGenericMethodDefinition || m.ReturnType != typeof(bool))
                    continue;
                var parameters = m.GetParameters();
                if (parameters.Length != 1) continue;
                var handlerType = parameters[0].ParameterType;
                if (!typeof(Delegate).IsAssignableFrom(handlerType)) continue;
                var invoke = handlerType.GetMethod("Invoke");
                if (invoke == null || invoke.ReturnType != typeof(void) || invoke.GetParameters().Length != 0)
                    continue;
                return new DispatcherQueueAccessor(hasAccessProp, m, handlerType);
            }
            catch
            {
                continue;
            }
        }
        return null;
    }

    // Runs `action` via the WinUI 3 DispatcherQueue when available.
    // Returns false when no usable queue exists (UWP/WPF, shutdown, or uninitialized) so
    // DispatchOnUIThread can try other dispatchers. Inline `action()` execution runs outside
    // the dispatcher-probe try/catch so callback exceptions are never swallowed or retried.
    private static bool TryDispatcherQueueInvoke(Action action)
    {
        var queue = Volatile.Read(ref s_uiDispatcherQueue) ?? TryCaptureUIDispatcherQueue();
        if (queue == null) return false;

        var accessor = GetDispatcherQueueAccessor(queue.GetType());
        if (accessor == null) return false;

        bool hasThreadAccess;
        try
        {
            hasThreadAccess = accessor.HasThreadAccess.GetValue(queue) is true;
        }
        catch
        {
            return false;
        }

        if (hasThreadAccess)
        {
            action();
            return true;
        }

        using var mre = new ManualResetEventSlim(false);
        try
        {
            var wrapped = new Action(() =>
            {
                try { action(); }
                finally { mre.Set(); }
            });
            var del = accessor.HandlerType == typeof(Action)
                ? wrapped
                : Delegate.CreateDelegate(accessor.HandlerType, wrapped.Target, wrapped.Method);
            // Wait only when TryEnqueue returns true; during shutdown it returns false
            // without running the callback, so waiting would deadlock.
            if (accessor.TryEnqueue.Invoke(queue, [del]) is not true) return false;
        }
        catch
        {
            return false;
        }

        mre.Wait();
        return true;
    }

    private static bool TryCoreApplicationInvoke(Action action)
    {
        object? dispatcher = null;
        bool hasAccess = false;
        try
        {
            foreach (var asm in AppDomain.CurrentDomain.GetAssemblies())
            {
                var coreAppType = asm.GetType("Windows.ApplicationModel.Core.CoreApplication");
                if (coreAppType == null) continue;
                var mainView = coreAppType.GetProperty("MainView", BindingFlags.Public | BindingFlags.Static)?.GetValue(null);
                if (mainView == null) continue;
                dispatcher = mainView.GetType().GetProperty("Dispatcher", BindingFlags.Public | BindingFlags.Instance)?.GetValue(mainView);
                if (dispatcher == null) continue;

                hasAccess = dispatcher.GetType()
                    .GetProperty("HasThreadAccess", BindingFlags.Public | BindingFlags.Instance)
                    ?.GetValue(dispatcher) is true;
                break;
            }
        }
        catch
        {
            return false;
        }

        if (dispatcher == null) return false;
        if (hasAccess)
        {
            action();
            return true;
        }

        using var mre = new ManualResetEventSlim(false);
        var wrapped = new Action(() => { try { action(); } finally { mre.Set(); } });
        bool enqueued = false;
        try
        {
            foreach (var m in dispatcher.GetType().GetMethods().Where(m => m.Name == "RunAsync"))
            {
                var parameters = m.GetParameters();
                if (parameters.Length != 2) continue;
                var enumType = parameters[0].ParameterType;
                object priority = enumType.IsEnum ? Enum.ToObject(enumType, 0) : Activator.CreateInstance(enumType)!;
                var handlerType = parameters[1].ParameterType;
                try
                {
                    var d = Delegate.CreateDelegate(handlerType, wrapped.Target, wrapped.Method);
                    m.Invoke(dispatcher, [priority, d]);
                    enqueued = true;
                    break;
                }
                catch { }
            }
        }
        catch
        {
            return false;
        }

        if (!enqueued) return false;
        mre.Wait();
        return true;
    }

    private static bool TryWpfDispatcherInvoke(Action action)
    {
        object? dispatcher = null;
        bool hasAccess = false;
        try
        {
            var wpfDispatcherType = AppDomain.CurrentDomain.GetAssemblies()
                .Select(a => a.GetType("System.Windows.Threading.Dispatcher"))
                .FirstOrDefault(t => t != null);
            if (wpfDispatcherType == null) return false;

            dispatcher = wpfDispatcherType
                .GetProperty("CurrentDispatcher", BindingFlags.Public | BindingFlags.Static)
                ?.GetValue(null);
            if (dispatcher == null) return false;

            hasAccess = dispatcher.GetType().GetMethod("CheckAccess")?.Invoke(dispatcher, null) is true;
        }
        catch
        {
            return false;
        }

        if (hasAccess)
        {
            action();
            return true;
        }

        using var mre = new ManualResetEventSlim(false);
        bool enqueued = false;
        try
        {
            var beginInvoke = dispatcher.GetType().GetMethod("BeginInvoke", [typeof(Action)])
                ?? dispatcher.GetType().GetMethods().FirstOrDefault(m => m.Name == "BeginInvoke" && m.GetParameters().Length == 1);
            if (beginInvoke == null) return false;
            beginInvoke.Invoke(dispatcher, [new Action(() => { try { action(); } finally { mre.Set(); } })]);
            enqueued = true;
        }
        catch
        {
            return false;
        }

        if (!enqueued) return false;
        mre.Wait();
        return true;
    }

    internal static void DispatchOnUIThread(Action action)
    {
        if (TryUIContextInvoke(action)) return;
        if (TryCoreApplicationInvoke(action)) return;
        if (TryDispatcherQueueInvoke(action)) return;
        if (TryWpfDispatcherInvoke(action)) return;
        action();
    }

    public static object? RunOnUIThread(int callbackId)
    {
        DispatchOnUIThread(() =>
        {
            unsafe
            {
                if (s_jsInvoker == null) return;
                byte* respPtr = null;
                int respLen = 0;
                s_jsInvoker(callbackId, null, 0, &respPtr, &respLen);
                if (respPtr != null && respLen > 0) Marshal.FreeHGlobal((IntPtr)respPtr);
            }
        });
        return null;
    }

    public static object? InvokeOnUIThread(Func<object?> callback)
    {
        object? result = null;
        Exception? captured = null;
        DispatchOnUIThread(() =>
        {
            try { result = callback(); }
            catch (Exception ex) { captured = ex; }
        });
        if (captured != null)
            ExceptionDispatchInfo.Capture(captured).Throw();
        return result;
    }
}
