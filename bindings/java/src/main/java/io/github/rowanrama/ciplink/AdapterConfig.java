package io.github.rowanrama.ciplink;

import java.time.Duration;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * The setup of an {@link Adapter}: ciplink as an EtherNet/IP I/O device that a Logix controller owns. Assemblies map
 * instance numbers to sizes in bytes. Setters chain; an option left unset keeps the adapter's default.
 */
public final class AdapterConfig {
    private final Map<String, Object> json = new LinkedHashMap<>();
    private final Map<String, Object> identity = new LinkedHashMap<>();
    private final Map<String, Object> inputs = new LinkedHashMap<>();
    private final Map<String, Object> outputs = new LinkedHashMap<>();
    private final Map<String, Object> configs = new LinkedHashMap<>();

    /** An adapter with no assemblies. */
    public AdapterConfig() {
    }

    /** Adds an input assembly (T-&gt;O, produced to the controller) of {@code size} bytes. */
    public AdapterConfig input(int instance, int size) {
        inputs.put(Integer.toString(instance), size);
        return this;
    }

    /** Adds an output assembly (O-&gt;T, consumed from the controller) of {@code size} bytes. */
    public AdapterConfig output(int instance, int size) {
        outputs.put(Integer.toString(instance), size);
        return this;
    }

    /** Adds a configuration assembly, sent by the controller with the Forward Open, of {@code size} bytes. */
    public AdapterConfig config(int instance, int size) {
        configs.put(Integer.toString(instance), size);
        return this;
    }

    /** ODVA vendor ID. 0 (the default) is a placeholder: a device shipped with an EDS needs its vendor's own ID. */
    public AdapterConfig vendorId(int vendorId) {
        identity.put("vendor_id", vendorId);
        return this;
    }

    /** Device type, by default 0x2B (generic device, keyable). */
    public AdapterConfig deviceType(int deviceType) {
        identity.put("device_type", deviceType);
        return this;
    }

    /** Product code. */
    public AdapterConfig productCode(int productCode) {
        identity.put("product_code", productCode);
        return this;
    }

    /** Major and minor revision. */
    public AdapterConfig revision(int major, int minor) {
        identity.put("revision", List.of(major, minor));
        return this;
    }

    /** Serial number. */
    public AdapterConfig serial(long serial) {
        identity.put("serial", serial);
        return this;
    }

    /** Product name: ASCII, at most 32 characters. */
    public AdapterConfig productName(String name) {
        identity.put("product_name", name);
        return this;
    }

    /** The application's name, shown by device browsers next to the ciplink badge. */
    public AdapterConfig appName(String name) {
        json.put("app_name", name);
        return this;
    }

    /** The application's version. */
    public AdapterConfig appVersion(String version) {
        json.put("app_version", version);
        return this;
    }

    /** The EDS served by the File object, so "Upload EDS from device" works. */
    public AdapterConfig eds(byte[] eds) {
        json.put("eds", eds.clone());
        return this;
    }

    /** The EDS file name the File object reports. */
    public AdapterConfig edsName(String name) {
        json.put("eds_name", name);
        return this;
    }

    /** The local IPv4 address to listen on (the network card multicast leaves from); 0.0.0.0 (default) for all. */
    public AdapterConfig bind(String address) {
        json.put("bind", address);
        return this;
    }

    /** TCP and UDP port of explicit messages and ListIdentity (default 44818); 0 picks a free one. */
    public AdapterConfig port(int port) {
        json.put("port", port);
        return this;
    }

    /** UDP port of class 1 I/O (default 2222); 0 picks a free one. */
    public AdapterConfig ioPort(int port) {
        json.put("io_port", port);
        return this;
    }

    /** The shortest RPI accepted (default 2 ms). */
    public AdapterConfig rpiMin(Duration rpi) {
        json.put("rpi_min", DriverOptions.seconds(rpi));
        return this;
    }

    /** The longest RPI accepted (default 3.2 s). */
    public AdapterConfig rpiMax(Duration rpi) {
        json.put("rpi_max", DriverOptions.seconds(rpi));
        return this;
    }

    /** The O-&gt;T connection point of input-only connections (default 238). */
    public AdapterConfig inputOnlyHeartbeat(int instance) {
        json.put("input_only_heartbeat", instance);
        return this;
    }

    /** The O-&gt;T connection point of listen-only connections (default 237). */
    public AdapterConfig listenOnlyHeartbeat(int instance) {
        json.put("listen_only_heartbeat", instance);
        return this;
    }

    /** Most TCP sessions served at once; a client beyond it is disconnected at once (default 64). */
    public AdapterConfig maxSessions(int sessions) {
        json.put("max_sessions", sessions);
        return this;
    }

    /** A TCP session that sends nothing for this long is closed; null never closes one (default 120 s). */
    public AdapterConfig idleTimeout(Duration timeout) {
        json.put("idle_timeout", DriverOptions.seconds(timeout));
        return this;
    }

    String toJson() {
        Map<String, Object> all = new LinkedHashMap<>(json);
        all.put("inputs", inputs);
        all.put("outputs", outputs);
        all.put("configs", configs);
        if (!identity.isEmpty()) {
            all.put("identity", identity);
        }
        return Json.write(all);
    }
}
