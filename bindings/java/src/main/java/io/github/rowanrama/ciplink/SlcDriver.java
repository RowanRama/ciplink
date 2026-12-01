package io.github.rowanrama.ciplink;

import java.util.List;
import java.util.Map;

/** An SLC 500 / MicroLogix driver (PCCC), with addresses like "N7:0", "F8:1{4}" or "B3:0/2". */
public final class SlcDriver extends AbstractCipDriver {
    /**
     * Makes the driver; it connects on {@link #open()}.
     *
     * @param path "ip", "ip:port" or a CIP route
     */
    public SlcDriver(String path, CipOptions options) {
        super(path, options, CiplinkLib.LIB::ciplink_slc_new);
    }

    /** {@link #SlcDriver(String, CipOptions)} with the default options. */
    public SlcDriver(String path) {
        this(path, new CipOptions());
    }

    /** Reads the processor type, such as "1747-L552"; null if unknown. */
    public String getProcessorType() {
        return (String) handle.json(CiplinkLib.LIB::ciplink_slc_processor_type);
    }

    /** Reads the data file directory: {"N7": {"elements": n, "length": bytes}, ...}. */
    public Map<String, Object> getFileDirectory() {
        return asMap(handle.json(CiplinkLib.LIB::ciplink_slc_file_directory));
    }

    /** Reads {@code numDataLogs} records of data log queue {@code queueNum} (null where none was read). */
    public List<Object> getDatalogQueue(int numDataLogs, int queueNum) {
        return asList(handle.json((p, out) ->
            CiplinkLib.LIB.ciplink_slc_datalog_queue(p, CiplinkLib.size(numDataLogs), (byte) queueNum, out)));
    }
}
