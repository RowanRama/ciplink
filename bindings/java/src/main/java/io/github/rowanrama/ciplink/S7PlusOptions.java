package io.github.rowanrama.ciplink;

/** Options of {@link S7PlusDriver}. Defaults: a 10 s socket timeout and a keep-alive after 15 s without traffic. */
public final class S7PlusOptions extends DriverOptions<S7PlusOptions> {
    /** Default options. */
    public S7PlusOptions() {
    }

    /** Browse the PLC's symbol table on {@link Driver#open()}. Default true. */
    public S7PlusOptions initTags(boolean init) {
        return put("init_tags", init);
    }

    /**
     * The SHA-256 fingerprint of the PLC certificate to require, hex with or without ':'; null accepts any
     * certificate (the default). A mismatch makes {@link Driver#open()} throw a {@link CommException}; see
     * {@link S7PlusDriver#getCertificateFingerprint()}.
     */
    public S7PlusOptions tlsFingerprint(String fingerprint) {
        return put("tls_fingerprint", fingerprint);
    }
}
