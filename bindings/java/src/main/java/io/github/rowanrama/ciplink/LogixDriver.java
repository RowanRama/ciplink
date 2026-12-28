package io.github.rowanrama.ciplink;

import com.sun.jna.Memory;
import com.sun.jna.ptr.ByteByReference;
import com.sun.jna.ptr.PointerByReference;
import java.time.Instant;
import java.time.temporal.ChronoUnit;
import java.util.Arrays;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * A ControlLogix / CompactLogix / GuardLogix / Micro800 driver (pycomm3's LogixDriver). Tags are Logix names:
 * "dint1", "udt1.member", "ary[2]", "ary[0]{10}" (10 elements), "dint1.3" (a bit), "Program:Main.tag".
 */
public final class LogixDriver extends AbstractCipDriver {
    /**
     * Makes the driver; it connects on {@link #open()}.
     *
     * @param path "ip", "ip/slot", "ip:port" or a CIP route such as "192.0.2.10/bp/2/enet/192.0.2.20/bp/0"
     * @throws InvalidArgumentException the path or options are invalid
     */
    public LogixDriver(String path, LogixOptions options) {
        super(path, options, CiplinkLib.LIB::ciplink_logix_new);
    }

    /** {@link #LogixDriver(String, LogixOptions)} with the default options. */
    public LogixDriver(String path) {
        this(path, new LogixOptions());
    }

    /** The uploaded tag definitions, by tag name. */
    public Map<String, Object> tags() {
        return asMap(handle.json(CiplinkLib.LIB::ciplink_tags));
    }

    /**
     * Uploads the tag list: controller tags ({@code program} null), all programs ("*") or one program. With
     * {@code cache} the result replaces {@link #tags()}; {@code tagNamespaceFilter} (null or "" for none) keeps only
     * the tags whose name (without "Program:X.") starts with it.
     */
    public List<Object> tagList(String program, boolean cache, String tagNamespaceFilter) {
        return asList(handle.json((p, out) ->
            CiplinkLib.LIB.ciplink_tag_list(p, program, (byte) (cache ? 1 : 0), tagNamespaceFilter, out)));
    }

    /** {@link #tagList(String, boolean, String)} of the controller tags, cached. */
    public List<Object> tagList() {
        return tagList(null, true, null);
    }

    /** The definition of a tag or member, such as "udt1.dint". */
    public Map<String, Object> tagInfo(String tagName) {
        return asMap(handle.json((p, out) -> CiplinkLib.LIB.ciplink_tag_info(p, tagName, out)));
    }

    /** The uploaded data type (UDT and AOI) definitions, by name. */
    public Map<String, Object> dataTypes() {
        return asMap(handle.json(CiplinkLib.LIB::ciplink_data_types));
    }

    /** Controller information read on open (product name, revision, serial, programs, tasks, ...). */
    public Map<String, Object> info() {
        return asMap(handle.json(CiplinkLib.LIB::ciplink_info));
    }

    /** Reads the PLC clock. The result's value is an {@link Instant}. */
    public Tag getPlcTime() {
        return withTime(Tag.oneFromJson(handle.jsonText(CiplinkLib.LIB::ciplink_get_plc_time)));
    }

    /** Sets the PLC clock to {@code time}, or to this computer's clock when null. */
    public Tag setPlcTime(Instant time) {
        long us = time == null ? -1 : ChronoUnit.MICROS.between(Instant.EPOCH, time);
        if (us < -1) {
            throw new IllegalArgumentException("the PLC clock starts in 1970");
        }
        return withTime(Tag.oneFromJson(handle.jsonText((p, out) -> CiplinkLib.LIB.ciplink_set_plc_time(p, us, out))));
    }

    /** Reads the controller program name. */
    public String getPlcName() {
        return (String) handle.json(CiplinkLib.LIB::ciplink_get_plc_name);
    }

    /** Reads the controller identity plus "keyswitch". */
    public Map<String, Object> getPlcInfo() {
        return asMap(handle.json(CiplinkLib.LIB::ciplink_get_plc_info));
    }

    /** Reloads the tag list if the controller's tag table changed; true if it did. */
    public boolean checkTagTable() {
        ByteByReference changed = new ByteByReference();
        handle.check(p -> CiplinkLib.LIB.ciplink_check_tag_table(p, changed));
        return changed.getValue() != 0;
    }

    /** The tag table version the tags were loaded at (5 numbers), or null if unknown. */
    public List<Object> tagTableVersion() {
        Object v = handle.json(CiplinkLib.LIB::ciplink_tag_table_version);
        return v instanceof List ? asList(v) : null;
    }

    /** Authenticates this connection for Description reads with the bundled credentials; the value is true on success. */
    public Tag authenticateMetadata() {
        return Tag.oneFromJson(handle.jsonText((p, out) ->
            CiplinkLib.LIB.ciplink_authenticate_metadata(p, null, CiplinkLib.size(0), null, CiplinkLib.size(0), out)));
    }

    /**
     * Authenticates this connection for Description reads with caller-supplied credentials: the signed certificate
     * and its unencrypted PKCS #1 or PKCS #8 DER RSA private key. The value is true on success; a refused handshake
     * is the result's error.
     *
     * @throws RequestException the credentials do not parse or do not match
     */
    public Tag authenticateMetadata(byte[] certificate, byte[] privateKeyDer) {
        Memory cert = CiplinkLib.memory(Objects.requireNonNull(certificate));
        Memory key = CiplinkLib.memory(Objects.requireNonNull(privateKeyDer));
        return Tag.oneFromJson(handle.jsonText((p, out) -> CiplinkLib.LIB.ciplink_authenticate_metadata(p, cert,
            CiplinkLib.size(certificate.length), key, CiplinkLib.size(privateKeyDer.length), out)));
    }

    /**
     * Reads tags like {@link #read}, but reads a structure (or a range of an array) once instead of several of its
     * members when that is cheaper at the connection's size.
     *
     * @param together structures whose requested members must come from one reply, whatever it costs; if they cannot,
     *     those tags get an error
     */
    public List<Tag> readPlanned(List<String> tags, String... together) {
        String[] names = names(tags);
        String[] whole = names(Arrays.asList(together));
        return Tag.listFromJson(handle.jsonText((p, out) -> CiplinkLib.LIB.ciplink_read_planned(p, names,
            CiplinkLib.size(names.length), whole, CiplinkLib.size(whole.length), out)));
    }

    /** Reads the Description of one tag in the project's default language; the value is the text. */
    public Tag getTagDescription(String tag) {
        return getTagDescriptions(List.of(tag), 0x7F, null).get(0);
    }

    /**
     * Reads the Descriptions of several tags.
     *
     * @param language the language code, 0x7F for the project's default
     * @param encoding null for utf-8, or "ascii", "latin-1", "cp1252"
     */
    public List<Tag> getTagDescriptions(List<String> tags, int language, String encoding) {
        String[] names = names(tags);
        return Tag.listFromJson(handle.jsonText((p, out) -> CiplinkLib.LIB.ciplink_get_tag_descriptions(p, names,
            CiplinkLib.size(names.length), (short) language, encoding, out)));
    }

    /** {@link #getTagDescriptions(List, int, String)} in the project's default language. */
    public List<Tag> getTagDescriptions(String... tags) {
        return getTagDescriptions(Arrays.asList(tags), 0x7F, null);
    }

    /**
     * Starts a controller-side trend: the controller samples {@code tags} (atomic tags, members or elements of up to
     * 32 bits, or bits such as "Tag.3") every period and the trend uploads them on a connection of its own. Close it
     * to stop it.
     *
     * @throws RequestException a tag cannot be trended
     */
    public Trend trend(List<String> tags, TrendOptions options) {
        String[] names = names(tags);
        String json = (options == null ? new TrendOptions() : options).toJson();
        return new Trend(handle.use(p -> {
            PointerByReference out = new PointerByReference();
            int status = CiplinkLib.LIB.ciplink_trend_start(p, names, CiplinkLib.size(names.length), json, out);
            if (status != 0) {
                CiplinkLib.LIB.ciplink_trend_free(out.getValue());
                CiplinkLib.check(status);
            }
            return out.getValue();
        }));
    }

    /** Starts a controller-side trend of {@code tags} sampled every 10 ms. */
    public Trend trend(String... tags) {
        return trend(Arrays.asList(tags), null);
    }

    private static Tag withTime(Tag tag) {
        if (tag.value() instanceof Map) {
            Object us = ((Map<?, ?>) tag.value()).get("microseconds");
            if (us instanceof Number) {
                Instant t = Instant.EPOCH.plus(((Number) us).longValue(), ChronoUnit.MICROS);
                return new Tag(tag.name(), t, tag.dataType(), tag.error());
            }
        }
        return tag;
    }
}
