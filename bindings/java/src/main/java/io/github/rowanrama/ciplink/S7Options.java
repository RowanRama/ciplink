package io.github.rowanrama.ciplink;

/** Options of {@link S7Driver} (classic S7comm). */
public final class S7Options extends DriverOptions<S7Options> {
    /** Default options. */
    public S7Options() {
    }

    /** Rack of the CPU, 0 to 7. Default 0. */
    public S7Options rack(int rack) {
        return put("rack", rack);
    }

    /** Slot of the CPU, 0 to 31: 2 on an S7-300, 1 on an S7-1200 / S7-1500. Default 1. */
    public S7Options slot(int slot) {
        return put("slot", slot);
    }

    /** Connection type, the high byte of the remote TSAP: 1 PG (default), 2 OP, 3 S7 basic. */
    public S7Options connectionType(int type) {
        return put("connection_type", type);
    }

    /** The local TSAP. Default 0x0100. */
    public S7Options localTsap(int tsap) {
        return put("local_tsap", tsap);
    }

    /** The remote TSAP instead of the one made of connection type, rack and slot; null (default) for that one. */
    public S7Options remoteTsap(Integer tsap) {
        return put("remote_tsap", tsap);
    }

    /** The PDU size asked for, 64 to 65535; the CPU answers with what it supports ({@link S7Driver#getPduSize()}). Default 960. */
    public S7Options pduSize(int bytes) {
        return put("pdu_size", bytes);
    }

    /** Most items in one request. Default 20. */
    public S7Options maxItems(int items) {
        return put("max_items", items);
    }
}
