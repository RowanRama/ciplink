using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.Marshalling;
using System.Text.Json.Nodes;

namespace Ciplink;

/// <summary>Options for <see cref="S7Driver"/>. <see cref="DriverOptions.ConnectionSize"/> is ignored.</summary>
public sealed class S7Options : DriverOptions
{
    /// <summary>Rack of the CPU, 0 to 7. Default 0.</summary>
    public int Rack { get; init; }

    /// <summary>Slot of the CPU, 0 to 31: 2 on an S7-300, 1 on an S7-1200 / S7-1500. Default 1.</summary>
    public int Slot { get; init; } = 1;

    /// <summary>Connection type, the high byte of the remote TSAP: 1 PG (default), 2 OP, 3 S7 basic.</summary>
    public int ConnectionType { get; init; } = 1;

    /// <summary>The local TSAP. Default 0x0100.</summary>
    public int LocalTsap { get; init; } = 0x0100;

    /// <summary>The remote TSAP instead of the one made of connection type, rack and slot; null (default) for that one.</summary>
    public int? RemoteTsap { get; init; }

    /// <summary>The PDU size asked for; 64 to 65535; the CPU answers with what it supports (see <see cref="S7Driver.PduSize"/>). Default 960.</summary>
    public int PduSize { get; init; } = 960;

    /// <summary>Most items in one request. Default 20.</summary>
    public int MaxItems { get; init; } = 20;

    internal override void AddTo(IDictionary<string, object?> json)
    {
        base.AddTo(json);
        json.Remove("connection_size");
        json["rack"] = Rack;
        json["slot"] = Slot;
        json["connection_type"] = ConnectionType;
        json["local_tsap"] = LocalTsap;
        json["remote_tsap"] = RemoteTsap;
        json["pdu_size"] = PduSize;
        json["max_items"] = MaxItems;
    }
}

/// <summary>
/// A classic S7comm driver (ISO-on-TCP) for Siemens S7-300 / S7-400 CPUs, and S7-1200 / S7-1500 CPUs with PUT/GET
/// access enabled (data blocks with optimized block access off). Tag names are absolute addresses: "DB1.DBX0.0",
/// "DB1.DBW2:INT", "DB1.DBD4:REAL{10}", "MW10", "I0.1", "Q1.0", "DB2.DBB0:STRING[20]", "T5", "C3". Reads queued
/// together go out as the fewest requests the negotiated PDU size allows. The CIP and symbol calls inherited from
/// <see cref="Driver"/> (<see cref="Driver.GenericMessage"/>, <see cref="Driver.GetIdentity"/>,
/// <see cref="Driver.ConnectionSize"/>, ...) throw <see cref="CiplinkException"/> (<see cref="CiplinkStatus.Unsupported"/>).
/// </summary>
public sealed class S7Driver : Driver
{
    /// <summary>Creates the driver; it connects on <see cref="Driver.Open"/>.</summary>
    /// <param name="path">"host" or "host:port" (port 102 by default).</param>
    /// <param name="options">Options, or null for the defaults.</param>
    /// <exception cref="CiplinkException">The path or options are invalid (a rack above 7 or slot above 31 is
    /// <see cref="CiplinkStatus.Request"/>).</exception>
    public S7Driver(string path, S7Options? options = null)
        : base(path, options ?? new S7Options(), Native.ciplink_s7_new) { }

    /// <summary>
    /// The CPU identity read from its system status lists: order_number, firmware, module_type, module_name,
    /// station_name, serial_number (null where the CPU gives none) and pdu_size.
    /// </summary>
    public JsonObject GetPlcInfo() => (JsonObject)CallNode((out IntPtr j) => Native.ciplink_get_plc_info(Handle, out j))!;

    /// <summary>The PDU size setup communication negotiated, 0 before the first open. No I/O.</summary>
    public int PduSize
    {
        get
        {
            Native.Check(Native.ciplink_s7_pdu_size(Handle, out ushort size));
            return size;
        }
    }
}

internal static partial class Native
{
    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    internal static partial int ciplink_s7_new(string path, string? optionsJson, out DriverHandle handle);

    [LibraryImport(Lib)]
    internal static partial int ciplink_s7_pdu_size(DriverHandle handle, out ushort size);
}
