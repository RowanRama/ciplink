package io.github.rowanrama.ciplink;

/** Options of {@link ModbusDriver}. The socket timeout defaults to 1 s (Modbus devices answer in milliseconds). */
public final class ModbusOptions extends DriverOptions<ModbusOptions> {
    /** Default options. */
    public ModbusOptions() {
    }

    /**
     * The map file (CSV, one row per tag: name, area, address, type, count, order, unit, scale, offset, units,
     * description, writable) that gives tag names, types and descriptions; null for plain addresses only.
     */
    public ModbusOptions mapFile(String path) {
        return put("map_file", path);
    }

    /** The map's CSV text itself, instead of {@link #mapFile}. */
    public ModbusOptions mapCsv(String csv) {
        return put("map_csv", csv);
    }

    /** Most registers in one read, 1 to 125. Default 125. */
    public ModbusOptions maxRegisters(int registers) {
        return put("max_registers", registers);
    }

    /** Most coils or discrete inputs in one read, 1 to 2000. Default 2000. */
    public ModbusOptions maxBits(int bits) {
        return put("max_bits", bits);
    }

    /** Most unrequested registers or bits between two tags merged into one read. Default 8. */
    public ModbusOptions maxGap(int gap) {
        return put("max_gap", gap);
    }

    /** Word order of tags without one: "ABCD" (default), "CDAB", "BADC" or "DCBA". */
    public ModbusOptions wordOrder(String order) {
        return put("word_order", order);
    }

    /** Always write with FC15/FC16, never FC05/FC06. Default false. */
    public ModbusOptions writeMultiple(boolean multiple) {
        return put("write_multiple", multiple);
    }

    /** A plain address the keep-alive reads instead of sending FC08, or null (the default). */
    public ModbusOptions keepAliveAddress(String address) {
        return put("keep_alive_address", address);
    }
}
