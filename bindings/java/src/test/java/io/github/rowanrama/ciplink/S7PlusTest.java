package io.github.rowanrama.ciplink;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.math.BigInteger;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.TimeUnit;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import org.junit.jupiter.api.Test;

/** S7PlusDriver against the S7comm-plus simulator: reads, writes, browse, CPU info, pinning, sessions. */
class S7PlusTest {
    private final Sim sim = Sim.s7plus();
    private final String fingerprint = fingerprint(sim.banner.get(0));

    private static String fingerprint(String line) {
        Matcher m = Pattern.compile("fingerprint (\\S+)").matcher(line);
        assertTrue(m.find(), line);
        return m.group(1);
    }

    private S7PlusDriver openPlc(S7PlusOptions options) {
        S7PlusDriver plc = new S7PlusDriver(sim.address, options);
        plc.open();
        return plc;
    }

    @Test
    void readsAndWritesWithS7Types() {
        try (S7PlusDriver plc = openPlc(new S7PlusOptions())) {
            assertTrue(plc.isConnected());
            List<Tag> r = plc.read("Line1.Conveyor.Speed", "Line1.Status", "Mode", "Line1.Nope");
            assertEquals(1.5, r.get(0).doubleValue());
            assertEquals("REAL", r.get(0).dataType());
            assertEquals(4660L, r.get(1).longValue());
            assertEquals("WORD", r.get(1).dataType());
            assertEquals(3L, r.get(2).longValue());
            assertEquals(ErrorKind.NOT_FOUND, r.get(3).error().kind());

            assertNull(plc.write("Line1.Label", "Batch7").error());
            assertEquals("Batch7", plc.read("Line1.Label").value());
            List<Tag> w = plc.write(Map.entry("Line1.Count", 42), Map.entry("Line1.Count", "x"));
            assertNull(w.get(0).error());
            assertEquals(ErrorKind.BAD_VALUE, w.get(1).error().kind());
            assertEquals(42L, plc.read("Line1.Count").longValue());
            assertEquals(42L, sim.command("{\"cmd\": \"value\", \"path\": \"Line1.Count\"}"));
            // an integer too big for 64 bits is refused with the integer in the message, not "1e+20"
            Tag big = plc.write("Line1.Count", new BigInteger("99999999999999999999"));
            assertEquals(ErrorKind.BAD_VALUE, big.error().kind());
            assertTrue(big.error().message().contains("99999999999999999999"), big.error().message());
        }
    }

    @Test
    void readsPastThePlcLimitAreSplit() {
        try (S7PlusDriver plc = openPlc(new S7PlusOptions().keepAlive(null))) {
            List<String> names = new ArrayList<>();
            for (int i = 1; i <= 250; i++) {
                names.add("Line1.Items[" + i + "]");
            }
            long before = sim.requests();
            List<Tag> r = plc.read(names);
            assertEquals(250, r.size());
            r.forEach(t -> assertNull(t.error()));
            assertEquals(3, sim.requests() - before);
        }
    }

    @Test
    void browseAndCpuInfo() {
        try (S7PlusDriver plc = openPlc(new S7PlusOptions())) {
            Map<String, Object> tags = plc.tags();
            Map<?, ?> line1 = (Map<?, ?>) tags.get("Line1");
            assertEquals("data_block", line1.get("kind"));
            assertEquals("Main line", line1.get("description"));
            assertNull(((Map<?, ?>) tags.get("StartButton")).get("description"));
            assertEquals("BOOL", ((Map<?, ?>) tags.get("StartButton")).get("type"));
            assertTrue(plc.dataTypes().containsKey("Recipe"));
            assertTrue(plc.tagList().stream().anyMatch(s -> "Line1.Conveyor.Speed".equals(((Map<?, ?>) s).get("name"))));
            Map<String, Object> info = plc.tagInfo("Line1.Hidden");
            assertEquals("INT", info.get("type"));
            assertEquals(false, info.get("hmi_accessible"));
            assertThrows(RequestException.class, () -> plc.tagInfo("Line1.Nope"));

            Map<String, Object> cpu = plc.getPlcInfo();
            assertEquals("PLC_Line1", cpu.get("name"));
            assertEquals(100L, cpu.get("max_read"));
            assertEquals(1, plc.getTagsVersion());
            assertFalse(plc.refreshTags());
            assertEquals(1, plc.getTagsVersion());
            assertEquals(Duration.ofSeconds(10), plc.getSocketTimeout());
        }
    }

    @Test
    void fingerprintIsExposedAndCanBePinned() {
        try (S7PlusDriver plc = new S7PlusDriver(sim.address)) {
            assertNull(plc.getCertificateFingerprint());
            plc.open();
            assertEquals(fingerprint, plc.getCertificateFingerprint());
        }
        try (S7PlusDriver pinned = openPlc(new S7PlusOptions()
            .tlsFingerprint(fingerprint.replace(":", "").toLowerCase(Locale.ROOT)))) {
            assertTrue(pinned.isConnected());
        }
        try (S7PlusDriver wrong = new S7PlusDriver(sim.address, new S7PlusOptions().tlsFingerprint("0".repeat(64)))) {
            assertThrows(CommException.class, wrong::open);
            assertEquals(fingerprint, wrong.getCertificateFingerprint());
        }
        assertThrows(RequestException.class,
            () -> new S7PlusDriver(sim.address, new S7PlusOptions().tlsFingerprint("zz")));
        // a misspelt key is refused, naming it, instead of opening without the pin
        InvalidArgumentException e = assertThrows(InvalidArgumentException.class,
            () -> new S7PlusDriver(sim.address, new S7PlusOptions().option("tls_fingerprnt", fingerprint)));
        assertTrue(e.getMessage().contains("unknown option \"tls_fingerprnt\""), e.getMessage());
    }

    @Test
    void asyncSubscriptionsAndReconnectEvents() throws Exception {
        ConcurrentLinkedQueue<ConnectionEvent> events = new ConcurrentLinkedQueue<>();
        try (S7PlusDriver plc = new S7PlusDriver(sim.address,
            new S7PlusOptions().reconnectMin(Duration.ofMillis(50)))) {
            plc.addConnectionListener(events::add);
            plc.open();

            CompletableFuture<List<Tag>> read = plc.readAsync("Line1.Status");
            CompletableFuture<List<Tag>> write = plc.writeAsync("Line1.Count", 5);
            assertEquals(4660L, read.get(10, TimeUnit.SECONDS).get(0).longValue());
            assertNull(write.get(10, TimeUnit.SECONDS).get(0).error());

            ConcurrentLinkedQueue<Long> seen = new ConcurrentLinkedQueue<>();
            try (Subscription sub = plc.subscribe(List.of("Line1.Count"), Duration.ofMillis(50),
                b -> b.tags().stream().filter(Tag::isOk).forEach(t -> seen.add(t.longValue())))) {
                Sim.waitFor(() -> seen.contains(5L), "the first value");
                plc.write("Line1.Count", 6);
                Sim.waitFor(() -> seen.contains(6L), "the change");
                assertFalse(sub.isClosed());
            }

            sim.command("{\"cmd\": \"fault\", \"fault\": {\"close_connections\": true}}");
            try {
                plc.read("Line1.Count");
            } catch (CiplinkException e) {
                // expected while the link is down
            }
            Sim.waitFor(() -> events.stream().filter(e -> e.type() == ConnectionEvent.Type.CONNECTED).count() >= 2,
                "the reconnect");
            assertTrue(events.stream().anyMatch(e -> e.type() == ConnectionEvent.Type.DISCONNECTED));
            assertTrue(events.stream().anyMatch(e -> e.type() == ConnectionEvent.Type.RECONNECTING));
            assertEquals(ConnectionState.CONNECTED, plc.getConnectionState());
            assertEquals(6L, plc.read("Line1.Count").longValue());
        }
    }
}
