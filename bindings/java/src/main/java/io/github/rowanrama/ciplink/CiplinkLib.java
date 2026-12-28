package io.github.rowanrama.ciplink;

import com.sun.jna.Callback;
import com.sun.jna.IntegerType;
import com.sun.jna.Library;
import com.sun.jna.Memory;
import com.sun.jna.Native;
import com.sun.jna.NativeLibrary;
import com.sun.jna.Pointer;
import com.sun.jna.Structure;
import com.sun.jna.ptr.ByteByReference;
import com.sun.jna.ptr.DoubleByReference;
import com.sun.jna.ptr.LongByReference;
import com.sun.jna.ptr.PointerByReference;
import com.sun.jna.ptr.ShortByReference;
import java.io.File;
import java.nio.charset.StandardCharsets;
import java.util.Map;

/**
 * JNA declarations of crates/ciplink-ffi/include/ciplink.h. Statuses and enums are C ints, C {@code bool} is a
 * byte, {@code size_t} is {@link SizeT}, and every returned {@code char*} is a {@link Pointer} freed with
 * {@code ciplink_string_free}.
 */
interface CiplinkLib extends Library {

    /** The loaded library: {@code ciplink.library.path}, then JNA's search (jna.library.path, system, the jar). */
    CiplinkLib LIB = load();

    private static CiplinkLib load() {
        Map<String, Object> options = Map.of(Library.OPTION_STRING_ENCODING, StandardCharsets.UTF_8.name());
        String path = System.getProperty("ciplink.library.path");
        if (path != null && !path.isEmpty()) {
            File file = new File(path);
            if (file.isFile()) {
                return Native.load(file.getAbsolutePath(), CiplinkLib.class, options);
            }
            NativeLibrary.addSearchPath("ciplink", file.getAbsolutePath());
        }
        return Native.load("ciplink", CiplinkLib.class, options);
    }

    /** C {@code size_t}. */
    final class SizeT extends IntegerType {
        private static final long serialVersionUID = 1L;

        public SizeT() {
            this(0);
        }

        public SizeT(long value) {
            super(Native.SIZE_T_SIZE, value, true);
        }
    }

    /** The {@code CiplinkMessage} struct. */
    @Structure.FieldOrder({"service", "class_code", "instance", "attribute", "request_data", "request_data_len",
        "connected", "unconnected_send", "route_path", "name"})
    final class Message extends Structure {
        public byte service;
        public int class_code;
        public int instance;
        public int attribute;
        public Pointer request_data;
        public SizeT request_data_len = new SizeT();
        public byte connected;
        public byte unconnected_send;
        public Pointer route_path;
        public Pointer name;
    }

    interface DoneCallback extends Callback {
        void invoke(Pointer user, int status, Pointer json);
    }

    interface ChangesCallback extends Callback {
        void invoke(Pointer user, Pointer json);
    }

    interface ConnectionCallback extends Callback {
        void invoke(Pointer user, Pointer eventJson);
    }

    interface LogCallback extends Callback {
        void invoke(Pointer user, int level, Pointer target, Pointer message);
    }

    interface NodeCallback extends Callback {
        byte invoke(Pointer user, Pointer nodeJson);
    }

    // drivers
    int ciplink_logix_new(String path, String options, PointerByReference out);

    int ciplink_slc_new(String path, String options, PointerByReference out);

    int ciplink_cip_new(String path, String options, PointerByReference out);

    int ciplink_modbus_new(String path, String options, PointerByReference out);

    int ciplink_s7_new(String path, String options, PointerByReference out);

    int ciplink_s7plus_new(String path, String options, PointerByReference out);

    int ciplink_opcua_new(String url, String options, PointerByReference out);

    void ciplink_driver_free(Pointer handle);

    int ciplink_open(Pointer handle);

    int ciplink_close(Pointer handle);

    byte ciplink_connected(Pointer handle);

    int ciplink_connection_size(Pointer handle, ShortByReference out);

    int ciplink_set_connection_size(Pointer handle, short size);

    int ciplink_socket_timeout(Pointer handle, DoubleByReference out);

    int ciplink_set_socket_timeout(Pointer handle, double seconds);

    int ciplink_read(Pointer handle, String[] tags, SizeT count, PointerByReference out);

    int ciplink_write(Pointer handle, String items, PointerByReference out);

    int ciplink_tags(Pointer handle, PointerByReference out);

    int ciplink_tag_list(Pointer handle, String program, byte cache, String filter, PointerByReference out);

    int ciplink_tag_info(Pointer handle, String name, PointerByReference out);

    int ciplink_data_types(Pointer handle, PointerByReference out);

    int ciplink_info(Pointer handle, PointerByReference out);

    int ciplink_get_plc_time(Pointer handle, PointerByReference out);

    int ciplink_set_plc_time(Pointer handle, long microseconds, PointerByReference out);

    int ciplink_generic_message(Pointer handle, Message message, PointerByReference out);

    int ciplink_send_connected(Pointer handle, Pointer message, SizeT len, PointerByReference reply, Pointer replyLen);

    int ciplink_send_unconnected(Pointer handle, Pointer message, SizeT len, PointerByReference reply, Pointer replyLen);

    int ciplink_get_plc_name(Pointer handle, PointerByReference out);

    int ciplink_get_plc_info(Pointer handle, PointerByReference out);

    int ciplink_get_module_info(Pointer handle, long slot, PointerByReference out);

    int ciplink_check_tag_table(Pointer handle, ByteByReference changed);

    int ciplink_tag_table_version(Pointer handle, PointerByReference out);

    int ciplink_read_planned(Pointer handle, String[] tags, SizeT count, String[] together, SizeT togetherCount,
        PointerByReference out);

    int ciplink_get_tag_descriptions(Pointer handle, String[] tags, SizeT count, short language, String encoding,
        PointerByReference out);

    int ciplink_authenticate_metadata(Pointer handle, Pointer cert, SizeT certLen, Pointer key, SizeT keyLen,
        PointerByReference out);

    int ciplink_slc_processor_type(Pointer handle, PointerByReference out);

    int ciplink_slc_datalog_queue(Pointer handle, SizeT numDataLogs, byte queueNum, PointerByReference out);

    int ciplink_slc_file_directory(Pointer handle, PointerByReference out);

    int ciplink_get_identity(Pointer handle, String route, PointerByReference out);

    int ciplink_get_app(Pointer handle, String route, PointerByReference out);

    int ciplink_get_ports(Pointer handle, String route, PointerByReference out);

    int ciplink_browse_port(Pointer handle, String route, short port, String nodes, SizeT workers,
        PointerByReference out);

    int ciplink_scan_port(Pointer handle, String route, short port, String nodes, SizeT workers,
        NodeCallback callback, Pointer user);

    int ciplink_list_identity(String path, PointerByReference out);

    int ciplink_discover(String broadcast, PointerByReference out);

    // trends and the tag server
    int ciplink_trend_start(Pointer handle, String[] tags, SizeT count, String options, PointerByReference out);

    int ciplink_trend_read(Pointer trend, PointerByReference out);

    int ciplink_trend_info(Pointer trend, PointerByReference out);

    int ciplink_trend_close(Pointer trend);

    void ciplink_trend_free(Pointer trend);

    int ciplink_server_start(String config, String options, PointerByReference out);

    int ciplink_server_address(Pointer server, PointerByReference out);

    int ciplink_server_stop(Pointer server);

    // library
    Pointer ciplink_last_error(Pointer handle);

    void ciplink_string_free(Pointer s);

    void ciplink_bytes_free(Pointer data, SizeT len);

    String ciplink_version();

    int ciplink_abi_version();

    int ciplink_set_log_callback(LogCallback callback, Pointer user, int level);

    // adapter
    int ciplink_adapter_start(String config, PointerByReference out);

    int ciplink_adapter_addresses(Pointer adapter, PointerByReference out);

    int ciplink_adapter_set_input(Pointer adapter, int instance, Pointer data, SizeT len);

    int ciplink_adapter_input(Pointer adapter, int instance, PointerByReference out, Pointer outLen);

    int ciplink_adapter_output(Pointer adapter, int instance, PointerByReference out, Pointer outLen,
        ByteByReference run);

    int ciplink_adapter_config(Pointer adapter, int instance, PointerByReference out, Pointer outLen);

    int ciplink_adapter_next_event(Pointer adapter, double timeoutSeconds, PointerByReference out);

    int ciplink_adapter_connections(Pointer adapter, PointerByReference out);

    int ciplink_adapter_set_detail(Pointer adapter, String detail);

    int ciplink_adapter_stats(Pointer adapter, PointerByReference out);

    int ciplink_adapter_stop(Pointer adapter);

    void ciplink_adapter_free(Pointer adapter);

    // modbus, opc ua, s7, s7comm-plus
    int ciplink_modbus_device_info(Pointer handle, int unit, PointerByReference out);

    int ciplink_modbus_tags(Pointer handle, PointerByReference out);

    int ciplink_modbus_send_pdu(Pointer handle, int unit, Pointer pdu, SizeT len, PointerByReference out,
        Pointer outLen);

    int ciplink_opcua_browse(Pointer handle, String node, PointerByReference out);

    int ciplink_s7_pdu_size(Pointer handle, ShortByReference out);

    int ciplink_s7plus_fingerprint(Pointer handle, PointerByReference out);

    int ciplink_s7plus_refresh_tags(Pointer handle, ByteByReference changed);

    int ciplink_s7plus_tags_version(Pointer handle, LongByReference version);

    // sessions
    int ciplink_read_async(Pointer handle, String[] tags, SizeT count, DoneCallback done, Pointer user,
        PointerByReference request);

    int ciplink_write_async(Pointer handle, String items, DoneCallback done, Pointer user,
        PointerByReference request);

    byte ciplink_request_cancel(Pointer request);

    void ciplink_request_free(Pointer request);

    int ciplink_subscribe(Pointer handle, String[] tags, SizeT count, String options, ChangesCallback onChanges,
        Pointer user, PointerByReference out);

    int ciplink_subscription_next(Pointer subscription, long timeoutMs, PointerByReference out);

    void ciplink_subscription_free(Pointer subscription);

    int ciplink_set_connection_callback(Pointer handle, ConnectionCallback callback, Pointer user);

    int ciplink_connection_state(Pointer handle);

    int ciplink_stats(Pointer handle, PointerByReference out);

    int ciplink_reset_stats(Pointer handle);

    // helpers

    /** A JSON-returning call. */
    @FunctionalInterface
    interface JsonCall {
        int call(PointerByReference out);
    }

    /** A call returning a byte buffer: {@code out} and a {@code size_t*} length. */
    @FunctionalInterface
    interface BytesCall {
        int call(PointerByReference out, Pointer len);
    }

    /** Copies a UTF-8 C string (null for NULL). */
    static String string(Pointer p) {
        return p == null ? null : p.getString(0, StandardCharsets.UTF_8.name());
    }

    /** Copies and frees a string the library returned. */
    static String takeString(Pointer p) {
        if (p == null) {
            return null;
        }
        try {
            return string(p);
        } finally {
            LIB.ciplink_string_free(p);
        }
    }

    /** Throws the {@link CiplinkException} of a non-OK status, with this thread's last error. */
    static void check(int status) {
        if (status != 0) {
            String message = takeString(LIB.ciplink_last_error(null));
            throw CiplinkException.of(status, message != null ? message : "ciplink call failed with status " + status);
        }
    }

    /** Runs a call that returns JSON text and takes ownership of the text. */
    static String json(JsonCall call) {
        PointerByReference out = new PointerByReference();
        int status = call.call(out);
        String text = takeString(out.getValue());
        check(status);
        return text != null ? text : "null";
    }

    /** Runs a JSON-returning call and parses the result (see {@link Json}). */
    static Object parsed(JsonCall call) {
        return Json.parse(json(call));
    }

    /** Runs a call that returns a byte buffer and takes ownership of the buffer. */
    static byte[] bytes(BytesCall call) {
        PointerByReference out = new PointerByReference();
        Memory len = new Memory(Native.SIZE_T_SIZE);
        len.clear();
        int status = call.call(out, len);
        byte[] result = takeBytes(out.getValue(), Native.SIZE_T_SIZE == 8 ? len.getLong(0) : len.getInt(0));
        check(status);
        return result;
    }

    /** Copies and frees a byte buffer the library returned (NULL is empty). */
    static byte[] takeBytes(Pointer data, long len) {
        if (data == null) {
            return new byte[0];
        }
        try {
            return data.getByteArray(0, Math.toIntExact(len));
        } finally {
            LIB.ciplink_bytes_free(data, new SizeT(len));
        }
    }

    /** Native memory holding {@code data} (never NULL, even when empty). */
    static Memory memory(byte[] data) {
        Memory m = new Memory(Math.max(1, data.length));
        m.write(0, data, 0, data.length);
        return m;
    }

    static SizeT size(long n) {
        return new SizeT(n);
    }
}
