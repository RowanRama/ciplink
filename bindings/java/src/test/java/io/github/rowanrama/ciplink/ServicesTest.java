package io.github.rowanrama.ciplink;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import org.junit.jupiter.api.Test;

/** The adapter, the tag server and controller-side trends. */
class ServicesTest {
    private static Adapter station() {
        return new Adapter(new AdapterConfig().input(100, 8).output(150, 4).config(199, 0).productName("Station")
            .productCode(7).revision(2, 3).appName("Station").bind("127.0.0.1").port(0).ioPort(0));
    }

    @Test
    void adapterServesItsAssemblies() {
        try (Adapter adapter = station()) {
            adapter.setInput(100, new byte[] {1, 2});
            assertArrayEquals(new byte[] {1, 2, 0, 0, 0, 0, 0, 0}, adapter.input(100));
            Adapter.Output output = adapter.output(150);
            assertFalse(output.run()); // nothing from a controller yet
            assertArrayEquals(new byte[4], output.data());
            assertEquals(0, adapter.config(199).length);
            assertNull(adapter.nextEvent(Duration.ofMillis(50)));
            assertTrue(adapter.connections().isEmpty());
            assertEquals(0L, adapter.stats().get("produced"));
            assertThrows(RequestException.class, () -> adapter.setInput(101, new byte[0]));
        }
    }

    @Test
    void aClientBeyondMaxSessionsIsDisconnected() {
        try (Adapter adapter = new Adapter(new AdapterConfig().input(100, 8).bind("127.0.0.1").port(0).ioPort(0)
            .maxSessions(0).idleTimeout(null)); CipDriver browser = new CipDriver(adapter.getAddress())) {
            assertThrows(CommException.class, browser::open);
        }
    }

    @Test
    void browsersReadItsIdentityAndAppLine() {
        try (Adapter adapter = station()) {
            adapter.setDetail("station 2");
            try (CipDriver browser = new CipDriver(adapter.getAddress())) {
                browser.open();
                assertEquals("Station", browser.getIdentity().get("product_name"));
                assertEquals(2L, ((java.util.Map<?, ?>) browser.getIdentity().get("revision")).get("major"));
                assertEquals("Station · station 2 · no connection", browser.getApp().get("summary"));
            }
        }
    }

    @Test
    void stopWakesAWaitingThreadAndLaterCallsThrow() throws Exception {
        try (Adapter adapter = station()) {
            AtomicBoolean entering = new AtomicBoolean();
            CompletableFuture<Object> waiting = CompletableFuture.supplyAsync(() -> {
                entering.set(true);
                return adapter.nextEvent(null); // waits until an event or the stop
            });
            Sim.waitFor(entering::get, "the waiting thread");
            adapter.stop();
            // woken with no event; or, if the stop won the race into the library, refused like any later call
            Object woken = waiting.handle((event, error) -> error == null ? event : error.getCause())
                .get(10, TimeUnit.SECONDS);
            assertTrue(woken == null || woken instanceof InvalidArgumentException, String.valueOf(woken));
            assertThrows(InvalidArgumentException.class, () -> adapter.input(100));
            adapter.stop(); // twice is fine
        }
    }

    @Test
    void aBadAdapterConfigIsRefused() {
        assertThrows(RequestException.class,
            () -> new Adapter(new AdapterConfig().input(100, 8).output(100, 4).port(0).ioPort(0)));
    }

    private static Path writeServerConfig() throws IOException {
        Path dir = Files.createTempDirectory("ciplink-java-server");
        Files.writeString(dir.resolve("tags.json"), "{\"Speed\": \"REAL\"}");
        Path config = dir.resolve("tagserver.toml");
        Files.writeString(config, "[server]\naudit_log = \"\"\npages_file = \"\"\n"
            + "[plc.P]\npath = \"192.0.2.1\"\nmock_tags = \"tags.json\"\n[token.t]\nsecret = \"s\"\n");
        return config;
    }

    private static String get(String url) throws IOException {
        HttpURLConnection c = (HttpURLConnection) new URL(url).openConnection();
        try {
            InputStream body = c.getResponseCode() >= 400 ? c.getErrorStream() : c.getInputStream();
            return body == null ? "" : new String(body.readAllBytes(), StandardCharsets.UTF_8);
        } finally {
            c.disconnect();
        }
    }

    @Test
    void tagServerServesUntilClosed() throws Exception {
        TagServer server = new TagServer(writeServerConfig().toString(), true, null, 0);
        assertTrue(server.getAddress().startsWith("127.0.0.1:"), server.getAddress());
        String[] health = {""};
        // 503, with the same body, until the PLC is connected
        Sim.waitFor(() -> {
            try {
                health[0] = get("http://" + server.getAddress() + "/health");
            } catch (IOException e) {
                return false;
            }
            return health[0].contains("\"P\":{\"state\":\"connected\"");
        }, "the mock PLC to connect");
        server.close();
        server.close(); // closing twice is fine
    }

    @Test
    void tagServerReportsABadConfig() {
        assertThrows(InvalidArgumentException.class, () -> new TagServer("no/such/tagserver.toml"));
    }

    private static List<Trend.Sample> collect(Trend trend, int count) {
        List<Trend.Sample> samples = new ArrayList<>();
        Sim.waitFor(() -> {
            samples.addAll(trend.read());
            return samples.size() >= count;
        }, count + " samples");
        return samples;
    }

    @Test
    void trendSamplesTypedValuesUntilStopped() {
        try (LogixDriver plc = new LogixDriver(Sim.logix().address)) {
            plc.open();
            List<String> tags = List.of("sint1", "udint1", "timer1.ACC", "timer1.TT", "dint_ary[2]", "bool_ary[5]");
            try (Trend trend = plc.trend(tags, new TrendOptions().periodMs(5))) {
                assertEquals("timer1.TT", trend.pens().get(3).tag());
                assertEquals("BOOL", trend.pens().get(3).dataType());
                assertTrue(trend.isRunning());
                List<Trend.Sample> samples = collect(trend, 2);
                List<Object> reads = new ArrayList<>();
                plc.read(tags).forEach(t -> reads.add(t.value()));
                assertEquals(reads, samples.get(0).values());
                assertEquals(trend.startTimeMicros() + samples.get(0).elapsedMicros(), samples.get(0).timestampMicros());
                long step = samples.get(1).elapsedMicros() - samples.get(0).elapsedMicros();
                assertTrue(Math.abs(step - 5000) <= 128, "step " + step);
                trend.stop();
                assertFalse(trend.isRunning());
                assertNull(trend.error());
            }
        }
    }

    @Test
    void trendWithADurationStopsByItself() {
        try (LogixDriver plc = new LogixDriver(Sim.logix().address)) {
            plc.open();
            try (Trend trend = plc.trend(List.of("dint1"), new TrendOptions().periodMs(5)
                .duration(Duration.ofMillis(50)))) {
                Sim.waitFor(() -> !trend.isRunning(), "the trend to stop");
                assertEquals(trend.received(), trend.read().size());
            }
        }
    }

    @Test
    void untrendableTagsThrowRequestErrors() {
        try (LogixDriver plc = new LogixDriver(Sim.logix().address)) {
            plc.open();
            assertThrows(RequestException.class, () -> plc.trend("lreal1"));
            assertThrows(CiplinkException.class, () -> plc.trend("str1"));
        }
    }
}
