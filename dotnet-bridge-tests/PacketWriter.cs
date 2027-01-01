using NativeScriptBridge;

namespace DotNetBridgeTests;

// Action<BinWriter> needs .NET 9: BinWriter is a ref struct.
internal delegate void PacketWriter(BinWriter writer);
