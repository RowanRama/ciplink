package io.github.rowanrama.ciplink;

import com.sun.jna.ptr.PointerByReference;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * A tag server (see {@code ciplink-server}) running in this process on threads of its own: it owns the PLC
 * connections of a config file and serves tag values to web apps over a WebSocket. {@link #close()} stops it:
 * pressed momentary buttons are released, the PLC connections closed and the audit log flushed.
 */
public final class TagServer implements AutoCloseable {
    private final NativeHandle handle;
    private final String address;

    /**
     * Starts the server of a config file (the TOML file of {@code ciplink-server run --config}) and returns once it
     * listens.
     *
     * @param mock serve simulated values from each PLC's {@code mock_tags} file
     * @param host overrides the config's host, or null
     * @param port overrides the config's port (0 picks a free port), or null
     * @throws InvalidArgumentException the config cannot be read or is wrong
     * @throws CommException            the port is taken
     */
    public TagServer(String configPath, boolean mock, String host, Integer port) {
        Map<String, Object> options = new LinkedHashMap<>();
        options.put("mock", mock);
        if (host != null) {
            options.put("host", host);
        }
        if (port != null) {
            options.put("port", port);
        }
        Ciplink.ensureAbi();
        PointerByReference out = new PointerByReference();
        CiplinkLib.check(CiplinkLib.LIB.ciplink_server_start(configPath, Json.write(options), out));
        handle = new NativeHandle("tag server", out.getValue(), CiplinkLib.LIB::ciplink_server_stop, null);
        address = handle.jsonText(CiplinkLib.LIB::ciplink_server_address);
    }

    /** {@link #TagServer(String, boolean, String, Integer)} with the config's host and port. */
    public TagServer(String configPath) {
        this(configPath, false, null, null);
    }

    /** The address the server listens on, such as {@code 127.0.0.1:8765}. */
    public String getAddress() {
        return address;
    }

    /** Stops the server and waits for it. Idempotent. */
    @Override
    public void close() {
        handle.close();
    }
}
