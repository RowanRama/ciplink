package io.github.rowanrama.ciplink;

import com.sun.jna.Memory;
import com.sun.jna.Pointer;
import com.sun.jna.ptr.ShortByReference;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.Predicate;

/**
 * The CIP calls of {@link LogixDriver}, {@link SlcDriver} and {@link CipDriver}: connection size, generic and raw
 * messages, and device browsing like RSWho. A route is relative to the device at the driver's IP address: "" is that
 * device, "bp/3" the module in slot 3 of its backplane, "bp/2/enet/192.0.2.20" a device behind the module in slot 2.
 */
public abstract class AbstractCipDriver extends Driver {
    private static final AtomicLong NEXT_SCAN = new AtomicLong(1);
    private static final Map<Long, Scan> SCANS = new ConcurrentHashMap<>();
    private static final CiplinkLib.NodeCallback ON_NODE = AbstractCipDriver::onNode;

    AbstractCipDriver(String path, DriverOptions<?> options, Create create) {
        super(path, options, create);
    }

    /** The connection size of the next Forward Open, 1 to 65535. */
    public int getConnectionSize() {
        ShortByReference out = new ShortByReference();
        handle.check(p -> CiplinkLib.LIB.ciplink_connection_size(p, out));
        return Short.toUnsignedInt(out.getValue());
    }

    /**
     * Sets the connection size of the next Forward Open (1 to 65535; above 511 uses a Large Forward Open), only while
     * the CIP connection is closed.
     *
     * @throws IllegalArgumentException the size is outside 1 to 65535
     * @throws RequestException         the connection is open
     */
    public void setConnectionSize(int bytes) {
        if (bytes < 1 || bytes > 0xFFFF) {
            throw new IllegalArgumentException("the connection size must be 1 to 65535");
        }
        handle.check(p -> CiplinkLib.LIB.ciplink_set_connection_size(p, (short) bytes));
    }

    /** Sends a CIP generic message; the result's value is the reply data as {@code byte[]} (null if none). */
    public Tag genericMessage(CipMessage message) {
        Objects.requireNonNull(message);
        CiplinkLib.Message m = new CiplinkLib.Message();
        m.service = (byte) message.service;
        m.class_code = message.classCode;
        m.instance = message.instance;
        m.attribute = message.attribute == null ? -1 : message.attribute;
        m.request_data = CiplinkLib.memory(message.requestData);
        m.request_data_len = CiplinkLib.size(message.requestData.length);
        m.connected = (byte) (message.connected ? 1 : 0);
        m.unconnected_send = (byte) (message.unconnectedSend ? 1 : 0);
        m.route_path = cString(message.routePath);
        m.name = cString(message.name);
        // the struct's Pointer fields hold the Memory buffers, so they live as long as the call
        return Tag.oneFromJson(handle.jsonText((p, out) -> CiplinkLib.LIB.ciplink_generic_message(p, m, out)));
    }

    /**
     * Sends a raw connected CIP message (service, request path and data, without the sequence count) over the current
     * CIP connection and returns the raw reply frame, encapsulation header included. It does not make the Forward
     * Open: a Logix {@link #open()} does, or send a connected {@link #genericMessage} first.
     */
    public byte[] sendConnected(byte[] message) {
        Memory m = CiplinkLib.memory(Objects.requireNonNull(message));
        return handle.use(p -> CiplinkLib.bytes((out, len) ->
            CiplinkLib.LIB.ciplink_send_connected(p, m, CiplinkLib.size(message.length), out, len)));
    }

    /** Sends a raw unconnected CIP message (SendRRData) and returns the raw reply frame. */
    public byte[] sendUnconnected(byte[] message) {
        Memory m = CiplinkLib.memory(Objects.requireNonNull(message));
        return handle.use(p -> CiplinkLib.bytes((out, len) ->
            CiplinkLib.LIB.ciplink_send_unconnected(p, m, CiplinkLib.size(message.length), out, len)));
    }

    /** Reads the identity of the module in backplane {@code slot} (product_name, serial, revision, ...). */
    public Map<String, Object> getModuleInfo(long slot) {
        return asMap(handle.json((p, out) -> CiplinkLib.LIB.ciplink_get_module_info(p, slot, out)));
    }

    /** Reads the identity of the device at {@code route} ("" for the device at the driver's address). */
    public Map<String, Object> getIdentity(String route) {
        return asMap(handle.json((p, out) -> CiplinkLib.LIB.ciplink_get_identity(p, route, out)));
    }

    /** Reads the identity of the device at the driver's address. */
    public Map<String, Object> getIdentity() {
        return getIdentity("");
    }

    /**
     * What the ciplink device at {@code route} runs (name, version, detail, summary, ciplink_version, assemblies,
     * connections), or null for any other device. {@code summary} is the line a device browser shows.
     */
    public Map<String, Object> getApp(String route) {
        Object app = handle.json((p, out) -> CiplinkLib.LIB.ciplink_get_app(p, route, out));
        return app instanceof Map ? asMap(app) : null;
    }

    /** {@link #getApp(String)} of the device at the driver's address. */
    public Map<String, Object> getApp() {
        return getApp("");
    }

    /**
     * The ports of the device at {@code route}: number, type, type_name, name, address, ip, netmask and nodes (the
     * addresses {@link #browsePort} probes).
     */
    public List<Object> getPorts(String route) {
        return asList(handle.json((p, out) -> CiplinkLib.LIB.ciplink_get_ports(p, route, out)));
    }

    /** {@link #getPorts(String)} of the device at the driver's address. */
    public List<Object> getPorts() {
        return getPorts("");
    }

    /**
     * Probes every address on {@code port} of the device at {@code route} ({@code nodes}, or null for the port's own)
     * from {@code workers} connections at once: route, address, identity (null if nothing answered) and error, in
     * address order. Each missing device may cost the bridge's ~4 s timeout.
     */
    public List<Object> browsePort(String route, int port, List<String> nodes, int workers) {
        String nodesJson = nodes == null ? null : Json.write(nodes);
        return asList(handle.json((p, out) -> CiplinkLib.LIB.ciplink_browse_port(p, route, (short) port, nodesJson,
            CiplinkLib.size(Math.max(workers, 1)), out)));
    }

    /** {@link #browsePort(String, int, List, int)} of the port's own addresses with 16 workers. */
    public List<Object> browsePort(String route, int port) {
        return browsePort(route, port, null, 16);
    }

    /**
     * {@link #browsePort}, calling {@code found} on this thread with each node as it answers (in any order) until it
     * returns false. An exception thrown by {@code found} stops the scan and is rethrown.
     */
    public void scanPort(String route, int port, Predicate<Map<String, Object>> found, List<String> nodes,
        int workers) {
        Objects.requireNonNull(found);
        String nodesJson = nodes == null ? null : Json.write(nodes);
        long id = NEXT_SCAN.getAndIncrement();
        Scan scan = new Scan(found);
        SCANS.put(id, scan);
        try {
            handle.check(p -> CiplinkLib.LIB.ciplink_scan_port(p, route, (short) port, nodesJson,
                CiplinkLib.size(Math.max(workers, 1)), ON_NODE, new Pointer(id)));
        } finally {
            SCANS.remove(id);
        }
        if (scan.error instanceof RuntimeException) {
            throw (RuntimeException) scan.error;
        }
        if (scan.error instanceof Error) {
            throw (Error) scan.error;
        }
    }

    /** {@link #scanPort(String, int, Predicate, List, int)} of the port's own addresses with 16 workers. */
    public void scanPort(String route, int port, Predicate<Map<String, Object>> found) {
        scanPort(route, port, found, null, 16);
    }

    private static final class Scan {
        final Predicate<Map<String, Object>> found;
        Throwable error;

        Scan(Predicate<Map<String, Object>> found) {
            this.found = found;
        }
    }

    private static byte onNode(Pointer user, Pointer nodeJson) {
        Scan scan = SCANS.get(Pointer.nativeValue(user));
        if (scan == null || scan.error != null) {
            return 0;
        }
        try {
            return (byte) (scan.found.test(asMap(Json.parse(CiplinkLib.string(nodeJson)))) ? 1 : 0);
        } catch (Throwable e) {
            scan.error = e;
            return 0;
        }
    }

    /** A NUL-terminated UTF-8 copy of {@code s}, or null. */
    static Memory cString(String s) {
        if (s == null) {
            return null;
        }
        byte[] bytes = s.getBytes(StandardCharsets.UTF_8);
        Memory m = new Memory(bytes.length + 1L);
        m.write(0, bytes, 0, bytes.length);
        m.setByte(bytes.length, (byte) 0);
        return m;
    }
}
