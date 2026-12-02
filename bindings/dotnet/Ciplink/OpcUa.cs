using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.Marshalling;
using System.Text.Json.Nodes;

namespace Ciplink;

/// <summary>
/// Options for <see cref="OpcUaDriver"/>. <see cref="DriverOptions.SocketTimeout"/> and
/// <see cref="DriverOptions.ConnectionSize"/> are ignored (<see cref="Timeout"/> is the request timeout), and so is
/// <see cref="DriverOptions.HexDump"/> (the library does not expose its frames).
/// </summary>
public sealed class OpcUaOptions : DriverOptions
{
    /// <summary>The timeout of each request, and of connecting (default 10 s).</summary>
    public TimeSpan Timeout { get; init; } = TimeSpan.FromSeconds(10);

    /// <summary>"None" (the default), "Basic256Sha256", "Aes128_Sha256_RsaOaep" or "Aes256_Sha256_RsaPss".</summary>
    public string SecurityPolicy { get; init; } = "None";

    /// <summary>"None" (the default), "Sign" or "SignAndEncrypt".</summary>
    public string SecurityMode { get; init; } = "None";

    /// <summary>User name of a username/password identity; null is anonymous (the default).</summary>
    public string? Username { get; init; }

    /// <summary>Password of <see cref="Username"/>.</summary>
    public string? Password { get; init; }

    /// <summary>
    /// The client certificate (DER or PEM), absolute or relative to <see cref="PkiDir"/>; null makes a self-signed one
    /// there on first use (with a security policy other than None).
    /// </summary>
    public string? CertificatePath { get; init; }

    /// <summary>The private key (PEM) of <see cref="CertificatePath"/>; set both or neither.</summary>
    public string? PrivateKeyPath { get; init; }

    /// <summary>
    /// The PKI directory (own certificate, trusted and rejected server certificates); null is per user:
    /// "ciplink/opcua-pki" in %LOCALAPPDATA% on Windows, else in $XDG_DATA_HOME (or ~/.local/share).
    /// </summary>
    public string? PkiDir { get; init; }

    /// <summary>
    /// Development only: accept any server certificate unchecked. False (the default) requires it in PkiDir/trusted
    /// and valid; an unknown one is refused and kept in PkiDir/rejected, from where moving it to trusted trusts it.
    /// </summary>
    public bool TrustServerCerts { get; init; }

    internal override void AddTo(IDictionary<string, object?> json)
    {
        base.AddTo(json);
        json.Remove("connection_size");
        json.Remove("socket_timeout");
        json["timeout"] = Timeout.TotalSeconds;
        json["security_policy"] = SecurityPolicy;
        json["security_mode"] = SecurityMode;
        json["username"] = Username;
        json["password"] = Password;
        json["certificate_path"] = CertificatePath;
        json["private_key_path"] = PrivateKeyPath;
        json["pki_dir"] = PkiDir;
        json["trust_server_certs"] = TrustServerCerts;
    }
}

/// <summary>
/// An OPC UA client (any OPC UA server: PLCs, gateways, SCADA). Tags are NodeId strings: "ns=2;s=Line1.Speed",
/// "i=2258", "nsu=urn:example;s=Line1.Speed"; a result's <see cref="Tag.DataType"/> is the OPC UA built-in type name
/// ("Double", "Int32[3]"). Subscriptions are OPC UA monitored items: the server reports changes. The library
/// reconnects after a lost connection, reactivating the session. The CIP calls inherited from <see cref="Driver"/>
/// and <see cref="Driver.SocketTimeout"/> throw <see cref="CiplinkException"/> (<see cref="CiplinkStatus.Unsupported"/>).
/// </summary>
public sealed class OpcUaDriver : Driver
{
    /// <summary>Creates the driver; it connects on <see cref="Driver.Open"/>.</summary>
    /// <param name="url">"opc.tcp://host:port/path" (port 4840 by default).</param>
    /// <param name="options">Options, or null for the defaults.</param>
    /// <exception cref="CiplinkException">The URL or options are invalid.</exception>
    public OpcUaDriver(string url, OpcUaOptions? options = null)
        : base(url, options ?? new OpcUaOptions(), Native.ciplink_opcua_new) { }

    /// <summary>
    /// The children of <paramref name="node"/> ("i=85", the Objects folder, to start): node_id, browse_name,
    /// display_name, node_class, data_type (a variable's type name, else null).
    /// </summary>
    public JsonArray Browse(string node = "i=85") =>
        (JsonArray)CallNode((out IntPtr j) => Native.ciplink_opcua_browse(Handle, node, out j))!;
}

internal static partial class Native
{
    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    internal static partial int ciplink_opcua_new(string url, string? optionsJson, out DriverHandle handle);

    [LibraryImport(Lib, StringMarshalling = StringMarshalling.Utf8)]
    internal static partial int ciplink_opcua_browse(DriverHandle handle, string node, out IntPtr json);
}
