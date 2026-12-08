package io.github.rowanrama.ciplink;

import com.sun.jna.ptr.ByteByReference;
import com.sun.jna.ptr.LongByReference;
import java.util.List;
import java.util.Map;

/**
 * A Siemens S7-1500 / S7-1200 driver over S7comm-plus with TLS (secure PG/HMI communication, S7-1500 firmware 2.9 and
 * later, S7-1200 4.5 and later). Tag names are TIA style: "Line1.Conveyor.Speed", "Line1.Items[3]", PLC tags of the I,
 * Q and M areas by their bare name. Reads queued together are merged, at most the PLC's limit (usually 100) items per
 * request.
 */
public final class S7PlusDriver extends Driver {
    /**
     * Makes the driver; it connects on {@link #open()}.
     *
     * @param path "host" or "host:port" (port 102 by default)
     * @throws RequestException a malformed fingerprint
     */
    public S7PlusDriver(String path, S7PlusOptions options) {
        super(path, options, CiplinkLib.LIB::ciplink_s7plus_new);
    }

    /** {@link #S7PlusDriver(String, S7PlusOptions)} with the default options. */
    public S7PlusDriver(String path) {
        this(path, new S7PlusOptions());
    }

    /**
     * Top-level tags (data blocks and I/Q/M PLC tags) by name: name, type, kind, softdatatype, dims, lower_bounds,
     * string_length, lid, member_crc, hmi_visible, hmi_accessible, hmi_read_only, description (a data block's
     * comment, else null). Empty before the first browse; no I/O.
     */
    public Map<String, Object> tags() {
        return asMap(handle.json(CiplinkLib.LIB::ciplink_tags));
    }

    /** The structure types the tags use, by name: name, rid, interface_timestamp, members. No I/O. */
    public Map<String, Object> dataTypes() {
        return asMap(handle.json(CiplinkLib.LIB::ciplink_data_types));
    }

    /**
     * Every symbol as a flat list (members of structures expanded): name, type, dims, access, crc, hmi_visible,
     * hmi_accessible, hmi_read_only. Browses first if needed.
     */
    public List<Object> tagList() {
        return asList(handle.json((p, out) -> CiplinkLib.LIB.ciplink_tag_list(p, null, (byte) 0, null, out)));
    }

    /**
     * One name resolved, as a {@link #tagList()} entry.
     *
     * @throws RequestException an unknown name
     */
    public Map<String, Object> tagInfo(String name) {
        return asMap(handle.json((p, out) -> CiplinkLib.LIB.ciplink_tag_info(p, name, out)));
    }

    /**
     * CPU information: name, order_number, serial_number, hardware_version, firmware, engineering_version, project,
     * protection_level, max_read, max_write.
     */
    public Map<String, Object> getPlcInfo() {
        return asMap(handle.json(CiplinkLib.LIB::ciplink_get_plc_info));
    }

    /**
     * "AB:CD:..." (SHA-256) of the certificate the PLC presented at the latest TLS handshake, null before one. A
     * certificate refused by {@link S7PlusOptions#tlsFingerprint} still sets it.
     */
    public String getCertificateFingerprint() {
        return (String) handle.json(CiplinkLib.LIB::ciplink_s7plus_fingerprint);
    }

    /** Browses the symbol table again; true if the tags or types changed. */
    public boolean refreshTags() {
        ByteByReference changed = new ByteByReference();
        handle.check(p -> CiplinkLib.LIB.ciplink_s7plus_refresh_tags(p, changed));
        return changed.getValue() != 0;
    }

    /** The number of browses whose result differed (0 before the first browse). No I/O. */
    public long getTagsVersion() {
        LongByReference out = new LongByReference();
        handle.check(p -> CiplinkLib.LIB.ciplink_s7plus_tags_version(p, out));
        return out.getValue();
    }
}
