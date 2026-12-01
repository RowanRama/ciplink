package io.github.rowanrama.ciplink;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;

/**
 * ModbusDriver against tools/sim/example_modbus.json, run as Modbus TCP and as RTU over TCP (the way a serial
 * gateway frames it), so RTU is tested without a serial port.
 */
class ModbusTest {
    private final String tcp = "tcp://" + Sim.modbusTcp().address;
    private final String rtu = "rtu+tcp://" + Sim.modbusRtu().address;
    private final String mapFile = Sim.REPO.resolve("tools/sim/example_modbus_map.csv").toString();

    private ModbusDriver open(String path) {
        ModbusDriver mb = new ModbusDriver(path, new ModbusOptions().mapFile(mapFile)
            .socketTimeout(Duration.ofMillis(500)));
        mb.open();
        return mb;
    }

    @Test
    void readsMapTagsAndPlainAddressesInBothFramings() {
        for (String path : List.of(tcp, rtu)) {
            try (ModbusDriver mb = open(path)) {
                assertTrue(mb.isConnected());
                List<Tag> r = mb.read("Pump1_Speed", "Totals", "Recipe", "Tank_Level", "Pump1_Fault", "hr0", "Nope");
                assertEquals(123.456, r.get(0).doubleValue(), 1e-4);
                assertEquals("REAL", r.get(0).dataType());
                // Totals[3] is the write test's
                assertEquals(List.of(120L, 135L, 99L), r.get(1).listValue().subList(0, 3));
                assertEquals("MIX-A", r.get(2).value());
                assertEquals(52.3, r.get(3).doubleValue(), 1e-9);
                assertEquals(true, r.get(4).value());
                assertEquals(59769L, r.get(5).value());
                assertFalse(r.get(6).isOk());
                assertEquals(ErrorKind.NOT_FOUND, r.get(6).error().kind());
            }
        }
    }

    @Test
    void writesCoilsRegistersAndARegisterBit() {
        try (ModbusDriver mb = open(tcp)) {
            List<Tag> w = mb.write(Map.entry("Totals[3]", 9), Map.entry("Horn", true),
                Map.entry("hr710:float32:badc", 3.5f), Map.entry("co60", true));
            w.forEach(t -> assertTrue(t.isOk(), t::toString));
            assertEquals(ErrorKind.ACCESS, mb.write("Drive_Status", 1).error().kind());
            assertFalse(mb.write("Pump1_Fault", true).isOk());
            List<Tag> r = mb.read("Totals[3]", "Horn", "hr710:float32:badc", "co60", "hr301");
            assertEquals(9L, r.get(0).value());
            assertEquals(true, r.get(1).value());
            assertEquals(3.5, r.get(2).value());
            assertEquals(true, r.get(3).value());
            assertEquals(0x10L, r.get(4).longValue() & 0x10);
        }
    }

    @Test
    void tagsDeviceInfoAndSendPdu() {
        try (ModbusDriver mb = open(rtu)) {
            List<Object> tags = mb.tags();
            assertEquals(10, tags.size());
            Map<?, ?> first = (Map<?, ?>) tags.get(0);
            assertEquals("Pump1_Speed", first.get("name"));
            assertEquals("Pump 1 speed setpoint", first.get("description"));
            assertEquals("float32", first.get("type"));
            assertEquals("CDAB", first.get("order"));
            assertEquals("LREAL", ((Map<?, ?>) tags.get(3)).get("cip_type"));
            assertEquals(4L, ((Map<?, ?>) tags.get(8)).get("bit"));

            Map<String, Object> info = mb.deviceInfo();
            assertEquals("ciplink", info.get("vendor_name"));
            assertEquals("SIM-MB", info.get("product_code"));
            assertNull(info.get("vendor_url"));
            assertThrows(ResponseException.class, () -> mb.deviceInfo(2));

            assertArrayEquals(new byte[] {3, 2, (byte) 0xE9, 0x79}, mb.sendPdu(new byte[] {3, 0, 0, 0, 1}));
            // holding 500 is a hole: exception 02
            assertThrows(ResponseException.class, () -> mb.sendPdu(new byte[] {3, 0x01, (byte) 0xF4, 0, 1}));
            assertThrows(NullPointerException.class, () -> mb.sendPdu(null));
        }
    }

    @Test
    void asyncCallsSubscriptionsAndConnectionEvents() throws Exception {
        try (ModbusDriver mb = new ModbusDriver(tcp, new ModbusOptions().mapFile(mapFile))) {
            ConcurrentLinkedQueue<ConnectionEvent.Type> events = new ConcurrentLinkedQueue<>();
            mb.addConnectionListener(e -> events.add(e.type()));
            mb.open();
            assertTrue(mb.writeAsync("co70", false).get(10, TimeUnit.SECONDS).get(0).isOk());
            List<Tag> r = mb.readAsync("co70", "Pump1_Speed").get(10, TimeUnit.SECONDS);
            assertEquals(false, r.get(0).value());

            ConcurrentLinkedQueue<Object> seen = new ConcurrentLinkedQueue<>();
            try (Subscription sub = mb.subscribe(List.of("co70"), Duration.ofMillis(20),
                b -> b.tags().forEach(t -> seen.add(t.value())))) {
                Sim.waitFor(() -> seen.contains(false), "the first value");
                mb.write("co70", true);
                Sim.waitFor(() -> seen.contains(true), "the change");
                assertFalse(sub.isClosed());
            }

            Sim.waitFor(() -> events.contains(ConnectionEvent.Type.CONNECTED), "the connected event");
            assertEquals(ConnectionState.CONNECTED, mb.getConnectionState());
            mb.disconnect();
            assertEquals(ConnectionState.CLOSED, mb.getConnectionState());
        }
    }

    @Test
    void cipCallsAreNotThereAndOptionsAreChecked() {
        try (ModbusDriver mb = new ModbusDriver(tcp)) {
            assertEquals(Duration.ofSeconds(1), mb.getSocketTimeout());
            mb.setSocketTimeout(Duration.ofSeconds(2));
            assertEquals(Duration.ofSeconds(2), mb.getSocketTimeout());
            assertThrows(InvalidArgumentException.class, () -> mb.setSocketTimeout(null));
            assertTrue(mb.tags().isEmpty());
        }
        assertThrows(InvalidArgumentException.class, () -> new ModbusDriver(tcp, new ModbusOptions().wordOrder("XYZW")));
        assertThrows(RequestException.class, () -> new ModbusDriver(tcp, new ModbusOptions().maxRegisters(126)));
        assertThrows(RequestException.class, () -> new ModbusDriver("udp://127.0.0.1"));
        // keep-alive off on a serial port is the default; setting it is allowed (the port is not opened here)
        new ModbusDriver("rtu://COM9?baud=19200&parity=E", new ModbusOptions().keepAlive(null)).close();
    }

    @Test
    void optionsJsonHasOnlyTheKeysSet() {
        Map<?, ?> o = (Map<?, ?>) Json.parse(new ModbusOptions().mapFile("m.csv").wordOrder("CDAB").toJson());
        assertEquals(Map.of("map_file", "m.csv", "word_order", "CDAB"), o);
        Map<?, ?> k = (Map<?, ?>) Json.parse(new ModbusOptions().keepAlive(null).toJson());
        assertTrue(k.containsKey("keep_alive"));
        assertNull(k.get("keep_alive"));
        assertEquals(5.0, ((Map<?, ?>) Json.parse(new ModbusOptions().keepAlive(Duration.ofSeconds(5)).toJson()))
            .get("keep_alive"));
    }
}
