package io.github.rowanrama.ciplink;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;

/** S7Driver against the classic S7 simulator: addresses, values checked against its raw bytes, CPU info, sessions. */
class S7Test {
    private final Sim sim = Sim.s7();

    @Test
    void readsAndWritesAddresses() {
        try (S7Driver plc = new S7Driver(sim.address)) {
            assertEquals(0, plc.getPduSize());
            plc.open();
            assertTrue(plc.isConnected());
            assertEquals(480, plc.getPduSize());
            List<Tag> r = plc.read("DB1.DBD0:REAL", "DB1.DBW4:INT", "DB1.DBB6:STRING[10]", "MW10", "I0.1", "DB9.DBW0");
            assertEquals(1.5, r.get(0).doubleValue());
            assertEquals("REAL", r.get(0).dataType());
            assertEquals(-300L, r.get(1).longValue());
            assertEquals("abc", r.get(2).value());
            assertEquals(7L, r.get(3).longValue());
            assertEquals("WORD", r.get(3).dataType());
            assertEquals(true, r.get(4).value());
            assertEquals(ErrorKind.NOT_FOUND, r.get(5).error().kind());

            List<Tag> w = plc.write(Map.entry("DB1.DBW200:INT", -2), Map.entry("MW50", "x"));
            assertNull(w.get(0).error());
            assertEquals(ErrorKind.BAD_VALUE, w.get(1).error().kind());
            assertEquals(List.of(0xFFL, 0xFEL),
                sim.command("{\"cmd\": \"bytes\", \"area\": \"DB\", \"db\": 1, \"start\": 200, \"count\": 2}"));

            Map<String, Object> cpu = plc.getPlcInfo();
            assertEquals("6ES7 000-0SIM0-0AB0", cpu.get("order_number"));
            assertEquals("V3.2.6", cpu.get("firmware"));
            assertEquals(480L, cpu.get("pdu_size"));
            assertEquals(Duration.ofSeconds(5), plc.getSocketTimeout());
        }
        assertThrows(RequestException.class, () -> new S7Driver(sim.address, new S7Options().slot(40)));
    }

    @Test
    void asyncSubscriptionsAndReconnectEvents() throws Exception {
        ConcurrentLinkedQueue<ConnectionEvent> events = new ConcurrentLinkedQueue<>();
        try (S7Driver plc = new S7Driver(sim.address, new S7Options().reconnectMin(Duration.ofMillis(50)))) {
            plc.addConnectionListener(events::add);
            plc.open();

            CompletableFuture<List<Tag>> read = plc.readAsync("MW10");
            CompletableFuture<List<Tag>> write = plc.writeAsync("MW60", 5);
            assertEquals(7L, read.get(10, TimeUnit.SECONDS).get(0).longValue());
            assertNull(write.get(10, TimeUnit.SECONDS).get(0).error());

            ConcurrentLinkedQueue<Long> seen = new ConcurrentLinkedQueue<>();
            try (Subscription sub = plc.subscribe(List.of("MW60"), Duration.ofMillis(50),
                b -> b.tags().stream().filter(Tag::isOk).forEach(t -> seen.add(t.longValue())))) {
                Sim.waitFor(() -> seen.contains(5L), "the first value");
                sim.command("{\"cmd\": \"set_bytes\", \"area\": \"M\", \"start\": 60, \"values\": [0, 6]}");
                Sim.waitFor(() -> seen.contains(6L), "the change");
                assertEquals(List.of("MW60"), sub.tags());
            }

            sim.command("{\"cmd\": \"fault\", \"fault\": {\"close_connections\": true}}");
            // the next request finds the link gone; the driver reconnects in the background
            try {
                plc.read("MW10");
            } catch (CiplinkException e) {
                // expected while the link is down
            }
            Sim.waitFor(() -> events.stream().filter(e -> e.type() == ConnectionEvent.Type.CONNECTED).count() >= 2,
                "the reconnect");
            assertTrue(events.stream().anyMatch(e -> e.type() == ConnectionEvent.Type.DISCONNECTED));
            assertEquals(ConnectionState.CONNECTED, plc.getConnectionState());
            assertEquals(6L, plc.read("MW60").longValue());
        }
    }
}
