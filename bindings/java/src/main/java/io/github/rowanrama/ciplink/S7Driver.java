package io.github.rowanrama.ciplink;

import com.sun.jna.ptr.ShortByReference;
import java.util.Map;

/**
 * A classic S7comm driver (ISO-on-TCP) for Siemens S7-300 / S7-400 CPUs, and S7-1200 / S7-1500 CPUs with PUT/GET
 * access enabled (data blocks with optimized block access off). Tag names are absolute addresses: "DB1.DBX0.0",
 * "DB1.DBW2:INT", "DB1.DBD4:REAL{10}", "MW10", "I0.1", "Q1.0", "DB2.DBB0:STRING[20]", "T5", "C3". Reads queued
 * together go out as the fewest requests the negotiated PDU size allows.
 */
public final class S7Driver extends Driver {
    /**
     * Makes the driver; it connects on {@link #open()}.
     *
     * @param path "host" or "host:port" (port 102 by default)
     * @throws RequestException a rack above 7 or a slot above 31
     */
    public S7Driver(String path, S7Options options) {
        super(path, options, CiplinkLib.LIB::ciplink_s7_new);
    }

    /** {@link #S7Driver(String, S7Options)} with the default options (rack 0, slot 1). */
    public S7Driver(String path) {
        this(path, new S7Options());
    }

    /**
     * The CPU identity read from its system status lists: order_number, firmware, module_type, module_name,
     * station_name, serial_number (null where the CPU gives none) and pdu_size.
     */
    public Map<String, Object> getPlcInfo() {
        return asMap(handle.json(CiplinkLib.LIB::ciplink_get_plc_info));
    }

    /** The PDU size setup communication negotiated, 0 before the first open. No I/O. */
    public int getPduSize() {
        ShortByReference out = new ShortByReference();
        handle.check(p -> CiplinkLib.LIB.ciplink_s7_pdu_size(p, out));
        return Short.toUnsignedInt(out.getValue());
    }
}
