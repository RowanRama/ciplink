package io.github.rowanrama.ciplink;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.TimeUnit;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import org.junit.jupiter.api.Test;

/** OpcUaDriver against the OPC UA simulator: reads, writes, browse, identities, security, subscriptions. */
class OpcUaTest {
    private final Sim sim = Sim.opcua();
    private final String url = group(sim.banner.get(0), "endpoint (\\S+)");
    private final int namespace = Integer.parseInt(group(sim.banner.get(1), "namespace (\\d+)"));

    private static String group(String line, String regex) {
        Matcher m = Pattern.compile(regex).matcher(line);
        assertTrue(m.find(), line);
        return m.group(1);
    }

    private String node(String name) {
        return "ns=" + namespace + ";s=" + name;
    }

    @Test
    void readsWritesAndBrowses() {
        try (OpcUaDriver ua = new OpcUaDriver(url, new OpcUaOptions().timeout(Duration.ofSeconds(5)))) {
            ua.open();
            assertTrue(ua.isConnected());
            List<Tag> r = ua.read(node("Line1.Speed"), node("Line1.Stamp"), node("No.Such"), "bad id");
            assertInstanceOf(Double.class, r.get(0).value()); // the other tests change it
            assertEquals("Double", r.get(0).dataType());
            assertTrue(r.get(1).stringValue().startsWith("2026-11-18T16:34:46"));
            assertEquals("DateTime", r.get(1).dataType());
            assertEquals(ErrorKind.NOT_FOUND, r.get(2).error().kind());
            assertEquals(ErrorKind.BAD_REQUEST, r.get(3).error().kind());

            assertNull(ua.write(node("Line1.Name"), "Mix9").error());
            assertEquals("Mix9", ua.read(node("Line1.Name")).value());
            List<Tag> w = ua.write(Map.entry(node("Line1.Count"), 41), Map.entry(node("Line1.Locked"), 1));
            assertNull(w.get(0).error());
            assertEquals(ErrorKind.ACCESS, w.get(1).error().kind());
            assertEquals(41L, sim.command("{\"cmd\": \"value\", \"name\": \"Line1.Count\"}"));

            Map<?, ?> speed = ua.browse(node("Line1")).stream().map(n -> (Map<?, ?>) n)
                .filter(n -> "Speed".equals(n.get("browse_name"))).findFirst().orElseThrow();
            assertEquals(node("Line1.Speed"), speed.get("node_id"));
            assertEquals("Double", speed.get("data_type"));
            assertTrue(ua.browse().stream().anyMatch(n -> node("Line1").equals(((Map<?, ?>) n).get("node_id"))));
            assertThrows(UnsupportedException.class, ua::getSocketTimeout);
        }
        assertThrows(RequestException.class, () -> new OpcUaDriver("192.0.2.1:4840"));
    }

    @Test
    void identitiesAndASignedEncryptedChannel() {
        try (OpcUaDriver ua = new OpcUaDriver(url, new OpcUaOptions().securityPolicy("Basic256Sha256")
            .securityMode("SignAndEncrypt").user("operator", "secret").trustServerCerts(true))) {
            ua.open();
            assertEquals(true, ua.read(node("Line1.Running")).value());
        }
        try (OpcUaDriver wrong = new OpcUaDriver(url, new OpcUaOptions().user("operator", "nope").reconnect(false))) {
            assertThrows(CommException.class, wrong::open);
        }
    }

    @Test
    void asyncCallsAndSubscriptions() throws Exception {
        try (OpcUaDriver ua = new OpcUaDriver(url)) {
            ua.open();
            String recipe = node("Line1.Recipe");
            assertNull(ua.writeAsync(recipe, new long[] {4, 5, 6}).get(10, TimeUnit.SECONDS).get(0).error());
            assertEquals("Int16[3]", ua.readAsync(recipe).get(10, TimeUnit.SECONDS).get(0).dataType());

            ConcurrentLinkedQueue<Double> seen = new ConcurrentLinkedQueue<>();
            try (Subscription sub = ua.subscribe(List.of(node("Line1.Speed")), Duration.ofMillis(50),
                b -> b.tags().stream().filter(Tag::isOk).forEach(t -> seen.add(t.doubleValue())))) {
                ua.write(node("Line1.Speed"), 2.5);
                Sim.waitFor(() -> seen.contains(2.5), "the first value");
                sim.command("{\"cmd\": \"set\", \"name\": \"Line1.Speed\", \"value\": 3.5}");
                Sim.waitFor(() -> seen.contains(3.5), "the change");
                assertEquals(1, sub.tags().size());
            }
            assertEquals(ConnectionState.CONNECTED, ua.getConnectionState());
            assertTrue(ua.stats().requests() > 0);
        }
    }
}
