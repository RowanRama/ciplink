package io.github.rowanrama.ciplink;

import java.util.List;

/**
 * An OPC UA client (any OPC UA server: PLCs, gateways, SCADA). Tags are NodeId strings: "ns=2;s=Line1.Speed",
 * "i=2258", "nsu=urn:example;s=Line1.Speed"; a result's {@link Tag#dataType()} is the OPC UA built-in type name
 * ("Double", "Int32[3]"). Subscriptions are OPC UA monitored items: the server reports changes. The library
 * reconnects after a lost connection, reactivating the session. {@link #getSocketTimeout()} throws
 * {@link UnsupportedException}: the request timeout is {@link OpcUaOptions#timeout}.
 */
public final class OpcUaDriver extends Driver {
    /**
     * Makes the client; it connects on {@link #open()}.
     *
     * @param url "opc.tcp://host:port/path" (port 4840 by default)
     * @throws RequestException a malformed URL
     */
    public OpcUaDriver(String url, OpcUaOptions options) {
        super(url, options, CiplinkLib.LIB::ciplink_opcua_new);
    }

    /** {@link #OpcUaDriver(String, OpcUaOptions)} with the default options. */
    public OpcUaDriver(String url) {
        this(url, new OpcUaOptions());
    }

    /**
     * The children of {@code node} ("i=85", the Objects folder, to start): node_id, browse_name, display_name,
     * node_class, data_type (a variable's type name, else null).
     */
    public List<Object> browse(String node) {
        return asList(handle.json((p, out) -> CiplinkLib.LIB.ciplink_opcua_browse(p, node, out)));
    }

    /** The children of the Objects folder ("i=85"). */
    public List<Object> browse() {
        return browse("i=85");
    }
}
