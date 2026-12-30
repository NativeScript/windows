using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Reflection;
using System.Reflection.Emit;
using System.Runtime.CompilerServices;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;
using System.Runtime.Versioning;
using System.Threading;
using System.Threading.Tasks;
using NativeScriptBridge;
using Xunit;

namespace DotNetBridgeTests;

[Collection("Bridge")]
[SupportedOSPlatform("windows")]
public sealed class UiDispatcherCaptureTests : IDisposable
{
    private static readonly TimeSpan TestTimeout = TimeSpan.FromSeconds(5);

    private static int s_lastCallbackId;
    private static int s_lastCallbackThreadId;
    private static int s_callbackCount;

    [UnmanagedCallersOnly(CallConvs = [typeof(CallConvCdecl)])]
    private static unsafe void CaptureJsInvoker(
        int id, byte* argsPtr, int argsLen, byte** respPtr, int* respLen)
    {
        s_lastCallbackId = id;
        s_lastCallbackThreadId = Environment.CurrentManagedThreadId;
        Interlocked.Increment(ref s_callbackCount);
        *respPtr = null;
        *respLen = 0;
    }

    private static unsafe int InvokeRegisterJsCallback(
        delegate* unmanaged[Cdecl]<int, byte*, int, byte**, int*, void> callback)
    {
        delegate* unmanaged[Cdecl]<delegate* unmanaged[Cdecl]<int, byte*, int, byte**, int*, void>, int> fn =
            &Bridge.RegisterJsCallback;
        return fn(callback);
    }

    private static T RunOffThread<T>(Func<T> func, string? timeoutMessage = null)
    {
        var task = Task.Run(func);
        var completed = Task.WhenAny(task, Task.Delay(TestTimeout)).GetAwaiter().GetResult();
        Assert.True(ReferenceEquals(completed, task), timeoutMessage ?? "Off-thread operation timed out.");
        return task.GetAwaiter().GetResult();
    }

    private static void RunOffThread(Action action, string? timeoutMessage = null) =>
        RunOffThread(() => { action(); return 0; }, timeoutMessage);

    public unsafe UiDispatcherCaptureTests()
    {
        Bridge.ResetDispatcherQueueForTesting();
        Bridge.ClearCaches();
        Bridge.s_jsInvoker = null;
        s_lastCallbackId = -1;
        s_lastCallbackThreadId = -1;
        s_callbackCount = 0;
    }

    public unsafe void Dispose()
    {
        Bridge.s_jsInvoker = null;
        Bridge.ResetDispatcherQueueForTesting();
        Bridge.ClearCaches();
    }

    private sealed class FakeDispatcherQueue : IDisposable
    {
        private readonly BlockingCollection<Action> _queue = new();
        private readonly Thread _thread;
        private readonly ManualResetEventSlim _started = new(false);
        private int _enqueueCount;
        private volatile bool _accepting = true;

        public int UiThreadId { get; private set; }
        public int EnqueueCount => Volatile.Read(ref _enqueueCount);

        public FakeDispatcherQueue()
        {
            _thread = new Thread(Pump) { IsBackground = true, Name = "FakeUiThread" };
            _thread.Start();
            _started.Wait();
        }

        private void Pump()
        {
            UiThreadId = Environment.CurrentManagedThreadId;
            _started.Set();
            foreach (var work in _queue.GetConsumingEnumerable())
            {
                work();
            }
        }

        public bool HasThreadAccess => Environment.CurrentManagedThreadId == UiThreadId;

        public bool TryEnqueue(Action callback)
        {
            Interlocked.Increment(ref _enqueueCount);
            if (!_accepting) return false;
            try
            {
                _queue.Add(callback);
                return true;
            }
            catch (InvalidOperationException)
            {
                return false;
            }
        }

        public void StopAccepting() => _accepting = false;

        public T RunOnFakeUiThread<T>(Func<T> func)
        {
            using var done = new ManualResetEventSlim(false);
            T result = default!;
            Exception? error = null;
            _queue.Add(() =>
            {
                try { result = func(); }
                catch (Exception ex) { error = ex; }
                finally { done.Set(); }
            });
            Assert.True(done.Wait(TestTimeout), "Fake UI thread did not complete work in time.");
            if (error != null) ExceptionDispatchInfo.Capture(error).Throw();
            return result;
        }

        public void Dispose()
        {
            _accepting = false;
            _queue.CompleteAdding();
            _thread.Join(TestTimeout);
            _queue.Dispose();
            _started.Dispose();
        }
    }

    private sealed class CustomDelegateDispatcherQueue : IDisposable
    {
        public delegate void FakeDispatcherQueueHandler();

        private readonly FakeDispatcherQueue _inner = new();

        public int UiThreadId => _inner.UiThreadId;
        public int EnqueueCount => _inner.EnqueueCount;
        public bool HasThreadAccess => _inner.HasThreadAccess;

        // 2-arg overload must be skipped in favor of the 1-arg TryEnqueue.
        public bool TryEnqueue(int priority, FakeDispatcherQueueHandler callback)
            => throw new InvalidOperationException("2-arg overload should not be selected.");

        public bool TryEnqueue(FakeDispatcherQueueHandler callback)
            => _inner.TryEnqueue(() => callback());

        public void Dispose() => _inner.Dispose();
    }

    private sealed class RejectingDispatcherQueue
    {
        private int _attempts;
        public int Attempts => Volatile.Read(ref _attempts);
        public bool HasThreadAccess => false;
        public bool TryEnqueue(Action callback)
        {
            Interlocked.Increment(ref _attempts);
            return false;
        }
    }

    private sealed class VoidTryEnqueueQueue
    {
        public bool HasThreadAccess => false;
        public void TryEnqueue(Action callback) { }
    }

    private sealed class ThrowingTryEnqueueQueue
    {
        public bool HasThreadAccess => false;
        public bool TryEnqueue(Action callback) => throw new InvalidOperationException("dispatcher broken");
    }

    private sealed class ThrowingHasThreadAccessQueue
    {
        public bool HasThreadAccess => throw new InvalidOperationException("access check failed");
        public bool TryEnqueue(Action callback) => true;
    }

    // Has a valid TryEnqueue(Action) that accepts callbacks without running them inline,
    // but omits HasThreadAccess — calling TryEnqueue on the same thread would deadlock.
    private sealed class MissingHasThreadAccessQueue
    {
        private int _enqueueAttempts;
        public int EnqueueAttempts => Volatile.Read(ref _enqueueAttempts);
        public bool TryEnqueue(Action callback)
        {
            Interlocked.Increment(ref _enqueueAttempts);
            return true;
        }
    }

    private sealed class NonBoolHasThreadAccessQueue
    {
        public string HasThreadAccess => "true";
        public bool TryEnqueue(Action callback) => true;
    }

    public static IEnumerable<object?[]> InvalidQueues()
    {
        yield return [null];
        yield return [new object()];
        yield return [new VoidTryEnqueueQueue()];
        yield return [new ThrowingTryEnqueueQueue()];
        yield return [new ThrowingHasThreadAccessQueue()];
        yield return [new MissingHasThreadAccessQueue()];
        yield return [new NonBoolHasThreadAccessQueue()];
    }

    [Fact]
    public void InvokeOnUIThread_OffThread_MarshalsOntoCapturedQueueThread()
    {
        using var queue = new FakeDispatcherQueue();
        Bridge.SetUIDispatcherQueue(queue);

        var callerThreadId = -1;
        var executedThreadId = -1;

        var result = RunOffThread(() =>
        {
            callerThreadId = Environment.CurrentManagedThreadId;
            return Bridge.InvokeOnUIThread(() =>
            {
                executedThreadId = Environment.CurrentManagedThreadId;
                return "from-ui";
            });
        });

        Assert.Equal("from-ui", result);
        Assert.NotEqual(callerThreadId, queue.UiThreadId);
        Assert.Equal(queue.UiThreadId, executedThreadId);
        Assert.Equal(1, queue.EnqueueCount);
    }

    [Fact]
    public void InvokeOnUIThread_OnUIThread_RunsInlineWithoutDeadlock()
    {
        using var queue = new FakeDispatcherQueue();
        Bridge.SetUIDispatcherQueue(queue);

        var (outerThread, innerThread, value) = queue.RunOnFakeUiThread(() =>
        {
            var outer = -1;
            var inner = -1;
            var res = Bridge.InvokeOnUIThread(() =>
            {
                outer = Environment.CurrentManagedThreadId;
                return Bridge.InvokeOnUIThread(() =>
                {
                    inner = Environment.CurrentManagedThreadId;
                    return 42;
                });
            });
            return (outer, inner, res);
        });

        Assert.Equal(queue.UiThreadId, outerThread);
        Assert.Equal(queue.UiThreadId, innerThread);
        Assert.Equal(42, value);
        Assert.Equal(0, queue.EnqueueCount);
    }

    [Fact]
    public void InvokeOnUIThread_CustomDelegateSignature_MarshalsOntoCapturedQueueThread()
    {
        using var queue = new CustomDelegateDispatcherQueue();
        Bridge.SetUIDispatcherQueue(queue);

        var executedThreadId = -1;
        var result = RunOffThread(() => Bridge.InvokeOnUIThread(() =>
        {
            executedThreadId = Environment.CurrentManagedThreadId;
            return "custom-delegate-ok";
        }));

        Assert.Equal("custom-delegate-ok", result);
        Assert.Equal(queue.UiThreadId, executedThreadId);
        Assert.Equal(1, queue.EnqueueCount);
    }

    [Fact]
    public void InvokeOnUIThread_CallbackThrows_PropagatesOnceWithoutDoubleExecution()
    {
        using var queue = new FakeDispatcherQueue();
        Bridge.SetUIDispatcherQueue(queue);

        int offThreadCalls = 0;
        var offThreadEx = Assert.Throws<InvalidOperationException>(() =>
            RunOffThread(() => Bridge.InvokeOnUIThread(() =>
            {
                Interlocked.Increment(ref offThreadCalls);
                throw new InvalidOperationException("off-thread-boom");
            })));
        Assert.Equal("off-thread-boom", offThreadEx.Message);
        Assert.Equal(1, offThreadCalls);

        int onThreadCalls = 0;
        var onThreadEx = Assert.Throws<InvalidOperationException>(() =>
            queue.RunOnFakeUiThread(() => Bridge.InvokeOnUIThread(() =>
            {
                Interlocked.Increment(ref onThreadCalls);
                throw new InvalidOperationException("on-thread-boom");
            })));
        Assert.Equal("on-thread-boom", onThreadEx.Message);
        Assert.Equal(1, onThreadCalls);

        Assert.Equal("still-alive", RunOffThread(() => Bridge.InvokeOnUIThread(() => "still-alive")));
    }

    [Fact]
    public void DispatchOnUIThread_InlineThrow_ExecutesOnceWithoutFallbackRetry()
    {
        using var queue = new FakeDispatcherQueue();
        Bridge.SetUIDispatcherQueue(queue);

        int calls = 0;
        var ex = Assert.Throws<InvalidOperationException>(() =>
            queue.RunOnFakeUiThread(() =>
            {
                Bridge.DispatchOnUIThread(() =>
                {
                    Interlocked.Increment(ref calls);
                    throw new InvalidOperationException("inline-boom");
                });
                return 0;
            }));

        Assert.Equal("inline-boom", ex.Message);
        Assert.Equal(1, calls);
        Assert.Equal(0, queue.EnqueueCount);
    }

    [Fact]
    public unsafe void RunOnUIThread_OffThread_MarshalsOntoCapturedQueueThread()
    {
        using var queue = new FakeDispatcherQueue();
        Bridge.SetUIDispatcherQueue(queue);
        Assert.Equal(0, InvokeRegisterJsCallback(&CaptureJsInvoker));

        var callerThreadId = -1;
        RunOffThread(() =>
        {
            callerThreadId = Environment.CurrentManagedThreadId;
            Bridge.RunOnUIThread(77);
        });

        Assert.NotEqual(callerThreadId, queue.UiThreadId);
        Assert.Equal(77, s_lastCallbackId);
        Assert.Equal(queue.UiThreadId, s_lastCallbackThreadId);
        Assert.Equal(1, s_callbackCount);
        Assert.Equal(1, queue.EnqueueCount);
    }

    [Fact]
    public unsafe void RunOnUIThread_OnUIThread_RunsInlineWithoutEnqueue()
    {
        using var queue = new FakeDispatcherQueue();
        Bridge.SetUIDispatcherQueue(queue);
        Assert.Equal(0, InvokeRegisterJsCallback(&CaptureJsInvoker));

        queue.RunOnFakeUiThread(() =>
        {
            Bridge.RunOnUIThread(88);
            return 0;
        });

        Assert.Equal(88, s_lastCallbackId);
        Assert.Equal(queue.UiThreadId, s_lastCallbackThreadId);
        Assert.Equal(1, s_callbackCount);
        Assert.Equal(0, queue.EnqueueCount);
    }

    [Fact]
    public unsafe void TryEnqueueReturnsFalse_DoesNotDeadlock_FallsBackToCallerThread()
    {
        var rejecting = new RejectingDispatcherQueue();
        Bridge.SetUIDispatcherQueue(rejecting);
        Assert.Equal(0, InvokeRegisterJsCallback(&CaptureJsInvoker));

        var invokeCallerThread = -1;
        var invokeExecutedThread = -1;
        var invokeResult = RunOffThread(() =>
        {
            invokeCallerThread = Environment.CurrentManagedThreadId;
            return Bridge.InvokeOnUIThread(() =>
            {
                invokeExecutedThread = Environment.CurrentManagedThreadId;
                return "shutdown-fallback";
            });
        }, "InvokeOnUIThread deadlocked when TryEnqueue returned false.");

        Assert.Equal("shutdown-fallback", invokeResult);
        Assert.Equal(invokeCallerThread, invokeExecutedThread);

        var runCallerThread = -1;
        RunOffThread(() =>
        {
            runCallerThread = Environment.CurrentManagedThreadId;
            Bridge.RunOnUIThread(99);
        }, "RunOnUIThread deadlocked when TryEnqueue returned false.");

        Assert.Equal(99, s_lastCallbackId);
        Assert.Equal(runCallerThread, s_lastCallbackThreadId);
        Assert.Equal(2, rejecting.Attempts);

        // Live queue transitioning to shutdown also must not deadlock.
        using var liveQueue = new FakeDispatcherQueue();
        Bridge.SetUIDispatcherQueue(liveQueue);
        Assert.Equal("before-shutdown", RunOffThread(() => Bridge.InvokeOnUIThread(() => "before-shutdown")));
        liveQueue.StopAccepting();
        Assert.Equal("after-shutdown", RunOffThread(() => Bridge.InvokeOnUIThread(() => "after-shutdown"),
            "InvokeOnUIThread deadlocked after queue stopped accepting."));
    }

    [Fact]
    public void ClearCaches_PreservesCapturedUIDispatcherQueue()
    {
        using var queue = new FakeDispatcherQueue();
        Bridge.SetUIDispatcherQueue(queue);

        Bridge.ClearCaches();

        var executedThreadId = -1;
        var result = RunOffThread(() => Bridge.InvokeOnUIThread(() =>
        {
            executedThreadId = Environment.CurrentManagedThreadId;
            return "preserved";
        }));

        Assert.Equal("preserved", result);
        Assert.Equal(queue.UiThreadId, executedThreadId);
        Assert.Equal(1, queue.EnqueueCount);

        Bridge.ResetDispatcherQueueForTesting();
        var fallbackCallerThread = -1;
        var fallbackExecutedThread = -1;
        RunOffThread(() =>
        {
            fallbackCallerThread = Environment.CurrentManagedThreadId;
            return Bridge.InvokeOnUIThread(() =>
            {
                fallbackExecutedThread = Environment.CurrentManagedThreadId;
                return null;
            });
        });
        Assert.Equal(fallbackCallerThread, fallbackExecutedThread);
    }

    [Theory]
    [MemberData(nameof(InvalidQueues))]
    public void NullOrInvalidQueue_FallsBackToCallerThreadWithoutDeadlock(object? candidate)
    {
        Bridge.SetUIDispatcherQueue(candidate);

        var callerThread = -1;
        var executedThread = -1;
        var result = RunOffThread(() =>
        {
            callerThread = Environment.CurrentManagedThreadId;
            return Bridge.InvokeOnUIThread(() =>
            {
                executedThread = Environment.CurrentManagedThreadId;
                return candidate?.GetType().Name ?? "null";
            });
        }, $"InvokeOnUIThread deadlocked for queue '{candidate?.GetType().Name ?? "null"}'.");

        Assert.Equal(candidate?.GetType().Name ?? "null", result);
        Assert.Equal(callerThread, executedThread);
        if (candidate is MissingHasThreadAccessQueue missing)
            Assert.Equal(0, missing.EnqueueAttempts);
    }

    [Fact]
    public void TryCaptureUIDispatcherQueue_CapturesViaReflection_NeverClobberedBySecondaryQueue_AndDoesNotPinCollectibleAlc()
    {
        var typeRef = RunReflectionCaptureScenario();

        for (int i = 0; i < 20 && typeRef.IsAlive; i++)
        {
            GC.Collect(GC.MaxGeneration, GCCollectionMode.Forced, blocking: true);
            GC.WaitForPendingFinalizers();
        }

        Assert.False(typeRef.IsAlive, "s_dispatcherQueueTypeRef pinned a Type from a collectible AssemblyLoadContext.");
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    private static WeakReference RunReflectionCaptureScenario()
    {
        using var uiQueue = new FakeDispatcherQueue();
        using var secondaryQueue = new FakeDispatcherQueue();

        // Dynamically emit Microsoft.UI.Dispatching.DispatcherQueue into a collectible assembly
        // so we verify reflection capture, non-clobbering, and non-pinning without polluting AppDomain.
        var asmBuilder = AssemblyBuilder.DefineDynamicAssembly(
            new AssemblyName("CollectibleWinUIDispatcher_" + Guid.NewGuid().ToString("N")),
            AssemblyBuilderAccess.RunAndCollect);
        var modBuilder = asmBuilder.DefineDynamicModule("Main");
        var typeBuilder = modBuilder.DefineType(
            "Microsoft.UI.Dispatching.DispatcherQueue",
            TypeAttributes.Public | TypeAttributes.Sealed | TypeAttributes.Class);

        var providerField = typeBuilder.DefineField(
            "Provider",
            typeof(Func<object?>),
            FieldAttributes.Public | FieldAttributes.Static);

        var getForCurrentThread = typeBuilder.DefineMethod(
            "GetForCurrentThread",
            MethodAttributes.Public | MethodAttributes.Static,
            typeof(object),
            Type.EmptyTypes);

        var il = getForCurrentThread.GetILGenerator();
        var retNull = il.DefineLabel();
        il.Emit(OpCodes.Ldsfld, providerField);
        il.Emit(OpCodes.Dup);
        il.Emit(OpCodes.Brfalse_S, retNull);
        il.Emit(OpCodes.Callvirt, typeof(Func<object?>).GetMethod("Invoke")!);
        il.Emit(OpCodes.Ret);
        il.MarkLabel(retNull);
        il.Emit(OpCodes.Pop);
        il.Emit(OpCodes.Ldnull);
        il.Emit(OpCodes.Ret);

        var dqType = typeBuilder.CreateType()!;
        var runtimeProviderField = dqType.GetField("Provider", BindingFlags.Public | BindingFlags.Static)!;

        try
        {
            // UI thread owns uiQueue; secondary thread owns secondaryQueue.
            runtimeProviderField.SetValue(null, new Func<object?>(() =>
            {
                var tid = Environment.CurrentManagedThreadId;
                if (tid == uiQueue.UiThreadId) return uiQueue;
                if (tid == secondaryQueue.UiThreadId) return secondaryQueue;
                return null;
            }));

            // 1. Eager capture on the UI thread discovers and caches uiQueue via reflection.
            var captured = uiQueue.RunOnFakeUiThread(() => Bridge.TryCaptureUIDispatcherQueue());
            Assert.Same(uiQueue, captured);

            // 2. Secondary thread with its own DispatcherQueue must NOT clobber or bypass uiQueue.
            var executedThreadId = secondaryQueue.RunOnFakeUiThread(() =>
            {
                Assert.Same(uiQueue, Bridge.TryCaptureUIDispatcherQueue());
                return (int)Bridge.InvokeOnUIThread(() => Environment.CurrentManagedThreadId)!;
            });

            Assert.Equal(uiQueue.UiThreadId, executedThreadId);
            Assert.Equal(1, uiQueue.EnqueueCount);
            Assert.Equal(0, secondaryQueue.EnqueueCount);

            return new WeakReference(dqType);
        }
        finally
        {
            runtimeProviderField.SetValue(null, null);
            // Clear s_uiDispatcherQueue only (leaving s_dispatcherQueueTypeRef populated) to prove
            // the type cache itself does not pin the collectible AssemblyLoadContext.
            Bridge.SetUIDispatcherQueue(null);
        }
    }
}
