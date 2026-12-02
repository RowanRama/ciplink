package io.github.rowanrama.ciplink;

import com.sun.jna.Memory;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * A Modbus TCP, RTU (serial) or RTU-over-TCP driver. Tag names come from the map file
 * ({@link ModbusOptions#mapFile}); anything else is a plain address such as "hr100:float32", "co5" or "ir10{4}"
 * (0-based protocol addresses: holding register 40001 is "hr0"). Reads queued together are merged into the fewest
 * Modbus requests.
 */
public final class ModbusDriver extends Driver {
    /**
     * Makes the driver; it connects on {@link #open()}.
     *
     * @param path "tcp://host[:port][?unit=N]", "rtu://PORT[?baud=..&amp;parity=..&amp;data=..&amp;stop=..&amp;unit=N]"
     *             or "rtu+tcp://host[:port][?unit=N]" (port 502 and unit 1 by default)
     * @throws CiplinkException the path, options or map file are invalid
     */
    public ModbusDriver(String path, ModbusOptions options) {
        super(path, options, CiplinkLib.LIB::ciplink_modbus_new);
    }

    /** {@link #ModbusDriver(String, ModbusOptions)} with the default options. */
    public ModbusDriver(String path) {
        this(path, new ModbusOptions());
    }

    /**
     * Reads Device Identification (FC43 / MEI 14) of {@code unit} (null: the path's unit): vendor_name,
     * product_code, revision, vendor_url, product_name, model_name, user_application_name (null where the device has
     * none).
     *
     * @throws ResponseException the device does not support it
     */
    public Map<String, Object> deviceInfo(Integer unit) {
        int u = unit == null ? -1 : unit;
        return asMap(handle.json((p, out) -> CiplinkLib.LIB.ciplink_modbus_device_info(p, u, out)));
    }

    /** {@link #deviceInfo(Integer)} of the path's unit. */
    public Map<String, Object> deviceInfo() {
        return deviceInfo(null);
    }

    /**
     * The map file's rows in file order (empty without a map): name, area, address, bit, type, cip_type, count,
     * order, unit, scale, offset, units, description, writable. No I/O.
     */
    public List<Object> tags() {
        return asList(handle.json(CiplinkLib.LIB::ciplink_modbus_tags));
    }

    /**
     * Sends one raw PDU (function code and data) to {@code unit} (null: the path's unit) and returns the reply PDU,
     * for functions the driver does not wrap.
     *
     * @throws ResponseException the device answered with an exception
     */
    public byte[] sendPdu(byte[] pdu, Integer unit) {
        Memory m = CiplinkLib.memory(Objects.requireNonNull(pdu));
        int u = unit == null ? -1 : unit;
        return handle.use(p -> CiplinkLib.bytes((out, len) ->
            CiplinkLib.LIB.ciplink_modbus_send_pdu(p, u, m, CiplinkLib.size(pdu.length), out, len)));
    }

    /** {@link #sendPdu(byte[], Integer)} to the path's unit. */
    public byte[] sendPdu(byte[] pdu) {
        return sendPdu(pdu, null);
    }
}
