package io.github.rowanrama.ciplink;

import com.sun.jna.Memory;
import com.sun.jna.ptr.ByteByReference;
import com.sun.jna.ptr.PointerByReference;
import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * A running adapter: ciplink as an EtherNet/IP I/O device that a Logix controller finds in RSWho and owns in its I/O
 * tree. The I/O runs on the library's threads, so a slow application never makes a packet late. It needs TCP/UDP
 * 44818 and UDP 2222 of its address to itself (or ports of its own, see {@link AdapterConfig#port}). Thread-safe: one
 * thread can wait in {@link #nextEvent} while others set inputs. {@link #close()} stops and frees it.
 */
public final class Adapter implements AutoCloseable {
    /** An output assembly's latest data and the controller's run bit. */
    public static final class Output {
        private final byte[] data;
        private final boolean run;

        Output(byte[] data, boolean run) {
            this.data = data;
            this.run = run;
        }

        /** The data. */
        public byte[] data() {
            return data.clone();
        }

        /** The run bit: false before the first packet and after the owner closed or timed out. */
        public boolean run() {
            return run;
        }
    }

    private final NativeHandle handle;
    private final String address;
    private final String ioAddress;

    /**
     * Starts the adapter: binds its ports and starts its I/O threads.
     *
     * @throws RequestException the config was refused (an instance used twice)
     * @throws CommException    a port is taken
     */
    public Adapter(AdapterConfig config) {
        Objects.requireNonNull(config);
        Ciplink.ensureAbi();
        PointerByReference out = new PointerByReference();
        CiplinkLib.check(CiplinkLib.LIB.ciplink_adapter_start(config.toJson(), out));
        handle = new NativeHandle("adapter", out.getValue(), CiplinkLib.LIB::ciplink_adapter_free,
            CiplinkLib.LIB::ciplink_adapter_stop);
        Map<?, ?> addresses;
        try {
            addresses = (Map<?, ?>) handle.json(CiplinkLib.LIB::ciplink_adapter_addresses);
        } catch (RuntimeException e) {
            handle.close();
            throw e;
        }
        address = (String) addresses.get("address");
        ioAddress = (String) addresses.get("io_address");
    }

    /** "ip:port" of explicit messages and ListIdentity. */
    public String getAddress() {
        return address;
    }

    /** "ip:port" of class 1 I/O. */
    public String getIoAddress() {
        return ioAddress;
    }

    /** Sets an input assembly's data, sent in the next T-&gt;O packets; shorter data leaves the rest zero. */
    public void setInput(int instance, byte[] data) {
        Memory m = CiplinkLib.memory(Objects.requireNonNull(data));
        handle.check(p -> CiplinkLib.LIB.ciplink_adapter_set_input(p, instance, m, CiplinkLib.size(data.length)));
    }

    /** An input assembly's current data. */
    public byte[] input(int instance) {
        return handle.use(p -> CiplinkLib.bytes((out, len) -> CiplinkLib.LIB.ciplink_adapter_input(p, instance, out, len)));
    }

    /** An output assembly's latest data and the controller's run bit. */
    public Output output(int instance) {
        ByteByReference run = new ByteByReference();
        byte[] data = handle.use(p -> CiplinkLib.bytes((out, len) ->
            CiplinkLib.LIB.ciplink_adapter_output(p, instance, out, len, run)));
        return new Output(data, run.getValue() != 0);
    }

    /** A configuration assembly's data, as the last Forward Open with data sent it. */
    public byte[] config(int instance) {
        return handle.use(p -> CiplinkLib.bytes((out, len) -> CiplinkLib.LIB.ciplink_adapter_config(p, instance, out, len)));
    }

    /**
     * The next event, waiting up to {@code timeout} (null: until one comes or the adapter stops); null if none came.
     * An event has {@code event}: {@code opened}, {@code closed} or {@code timed_out} with {@code connection},
     * {@code output} with {@code instance} (sent once until {@link #output} reads it), or {@code config} with
     * {@code instance} and {@code data}.
     */
    public Map<String, Object> nextEvent(Duration timeout) {
        double seconds = timeout == null ? -1 : DriverOptions.seconds(timeout);
        Object event = handle.json((p, out) -> CiplinkLib.LIB.ciplink_adapter_next_event(p, seconds, out));
        return event instanceof Map ? Driver.asMap(event) : null;
    }

    /**
     * The open class 1 connections: kind, originator, o_t_rpi and t_o_rpi (seconds), input, input_size, output (null
     * unless an owner), output_size, multicast, o_t_id and t_o_id.
     */
    public List<Object> connections() {
        return Driver.asList(handle.json(CiplinkLib.LIB::ciplink_adapter_connections));
    }

    /** Sets the application's status text that device browsers show, such as "station 2". */
    public void setDetail(String detail) {
        Objects.requireNonNull(detail);
        handle.check(p -> CiplinkLib.LIB.ciplink_adapter_set_detail(p, detail));
    }

    /** I/O timing counters: produced packets, late ones (1 ms or more) and max_late (seconds). */
    public Map<String, Object> stats() {
        return Driver.asMap(handle.json(CiplinkLib.LIB::ciplink_adapter_stats));
    }

    /**
     * Stops the adapter: a thread waiting in {@link #nextEvent} returns null within 0.1 s; later calls throw
     * {@link InvalidArgumentException}. Stopping twice is fine.
     */
    public void stop() {
        handle.check(CiplinkLib.LIB::ciplink_adapter_stop);
    }

    /** Stops and frees the adapter. Idempotent. */
    @Override
    public void close() {
        handle.close();
    }
}
