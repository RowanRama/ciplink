package io.github.rowanrama.ciplink;

/** Options of {@link SlcDriver} and {@link CipDriver}. */
public final class CipOptions extends DriverOptions<CipOptions> {
    /** Default options. */
    public CipOptions() {
    }

    /**
     * Connection size of the Forward Open in bytes, 1 to 65535; above 511 uses a Large Forward Open. Default 4000
     * (SLC 500).
     */
    public CipOptions connectionSize(int bytes) {
        return put("connection_size", bytes);
    }
}
