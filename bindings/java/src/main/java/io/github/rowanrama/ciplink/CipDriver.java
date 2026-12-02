package io.github.rowanrama.ciplink;

import java.util.List;
import java.util.Map;

/**
 * A plain CIP driver for any EtherNet/IP device: generic messages, raw messages and browsing. Reads, writes,
 * subscriptions, stats and connection listeners throw {@link UnsupportedException}.
 */
public final class CipDriver extends AbstractCipDriver {
    /** Makes the driver; it connects on {@link #open()}. */
    public CipDriver(String path, CipOptions options) {
        super(path, options, CiplinkLib.LIB::ciplink_cip_new);
    }

    /** {@link #CipDriver(String, CipOptions)} with the default options. */
    public CipDriver(String path) {
        this(path, new CipOptions());
    }

    /** Asks one device for its identity (ListIdentity), without a session; null when it does not answer. */
    public static Map<String, Object> listIdentity(String path) {
        Ciplink.ensureAbi();
        Object identity = CiplinkLib.parsed(out -> CiplinkLib.LIB.ciplink_list_identity(path, out));
        return identity instanceof Map ? asMap(identity) : null;
    }

    /**
     * Broadcasts ListIdentity (UDP) to {@code broadcast} (null for 255.255.255.255) and returns every device that
     * answers. Takes a few seconds.
     */
    public static List<Object> discover(String broadcast) {
        Ciplink.ensureAbi();
        return asList(CiplinkLib.parsed(out -> CiplinkLib.LIB.ciplink_discover(broadcast, out)));
    }
}
