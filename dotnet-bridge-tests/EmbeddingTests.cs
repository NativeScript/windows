using System;
using System.IO;
using System.Linq;
using System.Collections.Concurrent;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using NativeScriptBridge;
using Xunit;

namespace DotNetBridgeTests;

[Collection("Bridge")]
public sealed class EmbeddingTests : IDisposable
{
    private sealed class LoopContext : SynchronizationContext, IDisposable
    {
        private readonly BlockingCollection<(SendOrPostCallback, object?)> _queue = new();
        private readonly Thread _thread;
        public int ThreadId;

        public LoopContext()
        {
            var ready = new ManualResetEventSlim();
            _thread = new Thread(() =>
            {
                ThreadId = Environment.CurrentManagedThreadId;
                Bridge.SetUIContext(this);
                ready.Set();
                foreach (var (callback, state) in _queue.GetConsumingEnumerable()) callback(state);
            }) { IsBackground = true };
            _thread.Start();
            ready.Wait();
        }

        public override void Post(SendOrPostCallback d, object? state) => _queue.Add((d, state));

        public void Dispose() => _queue.CompleteAdding();
    }

    public void Dispose() => Bridge.SetUIContext(null);

    [Fact]
    public void InvokeOnUIThread_RunsOnTheContextsThread()
    {
        using var ui = new LoopContext();
        Assert.NotEqual(ui.ThreadId, Environment.CurrentManagedThreadId);
        Assert.Equal(ui.ThreadId, Bridge.InvokeOnUIThread(() => Environment.CurrentManagedThreadId));
    }

    [Fact]
    public void InvokeOnUIThread_RunsInlineOnTheUIThread()
    {
        using var ui = new LoopContext();
        var nested = Bridge.InvokeOnUIThread(() => Bridge.InvokeOnUIThread(() => Environment.CurrentManagedThreadId));
        Assert.Equal(ui.ThreadId, nested);
    }

    [Fact]
    public void DispatchOnUIThread_RethrowsOnTheCaller()
    {
        using var ui = new LoopContext();
        var e = Assert.Throws<InvalidOperationException>(() => Bridge.DispatchOnUIThread(() => throw new InvalidOperationException("boom")));
        Assert.Equal("boom", e.Message);
    }

    [Fact]
    public void PlatformAssemblies_AcceptsPrecompiledAssemblies()
    {
        var paths = string.Join(Path.PathSeparator, Path.Combine("fw", "Tizen.NUI.ni.dll"), Path.Combine("fw", "System.Runtime.dll"));
        Assert.Equal(new[] { "System.Runtime", "Tizen.NUI" }, Bridge.PlatformAssemblies(paths).Keys.OrderBy(n => n, StringComparer.Ordinal));
    }

    [Theory]
    [InlineData("System.Net.Mail.MailAddress", "System.Net.Mail")]
    [InlineData("System.Formats.Asn1.AsnReader", "System.Formats.Asn1")]
    [InlineData("System.IO.Compression.ZipFile", "System.IO.Compression.ZipFile")]
    [InlineData("System.Net.NetworkInformation.Ping", "System.Net.Ping")]
    [InlineData("System.Collections.Frozen.FrozenSet", "System.Collections.Immutable")]
    public void ResolveType_LoadsFrameworkAssemblies(string type, string assembly)
    {
        Assert.Equal(assembly, Bridge.ResolveType(null, type)?.Assembly.GetName().Name);
        Assert.Null(Bridge.ResolveType(null, type + "Missing"));
    }

    [Fact]
    public void FindPlatformAssembly_SearchesRelatedAssemblies()
    {
        Assert.Equal("System.Collections.Immutable", Bridge.FindPlatformAssembly("System.Collections.Frozen.FrozenSet"));
        Assert.Null(Bridge.FindPlatformAssembly("System.Collections.Frozen"));
        Assert.Null(Bridge.FindPlatformAssembly("System.Uri"));
    }

    [Fact]
    public unsafe void EntryPoints_AnswerNativeCalls()
    {
        var entry = Bridge.GetEntryPoints();
        Assert.NotEqual(IntPtr.Zero, entry.RegisterJsCallback);
        Assert.NotEqual(IntPtr.Zero, entry.RegisterJsCallbackRelease);

        // Static call 0x02: System.Math.Max(3, 7)
        var w = new MemoryStream();
        void Str(string s)
        {
            w.Write(BitConverter.GetBytes((ushort)s.Length));
            w.Write(Encoding.UTF8.GetBytes(s));
        }
        w.WriteByte(0x02);
        Str("System.Math");
        Str("");
        Str("Max");
        w.WriteByte(2);
        foreach (var n in new[] { 3, 7 })
        {
            w.WriteByte(0x03);
            w.Write(BitConverter.GetBytes(n));
        }
        var request = w.ToArray();
        byte* response = null;
        int length = 0;
        fixed (byte* p = request)
        {
            var invoke = (delegate* unmanaged[Cdecl]<byte*, int, byte**, int*, int>)entry.InvokeBinary;
            Assert.Equal(0, invoke(p, request.Length, &response, &length));
        }
        Assert.Equal(new byte[] { 0x03, 7, 0, 0, 0 }, new ReadOnlySpan<byte>(response, length).ToArray());
        ((delegate* unmanaged[Cdecl]<byte*, void>)entry.Free)(response);
    }
}
