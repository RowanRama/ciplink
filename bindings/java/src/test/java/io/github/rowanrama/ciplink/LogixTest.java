package io.github.rowanrama.ciplink;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Files;
import java.time.Duration;
import java.time.Instant;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.stream.Collectors;
import org.junit.jupiter.api.Test;

/** LogixDriver, SlcDriver and CipDriver against the Logix and SLC simulators. */
class LogixTest {
    private static final byte[] PRODUCT_CODE_REQUEST = {0x0e, 0x03, 0x20, 0x01, 0x24, 0x01, 0x30, 0x03};
    private static final byte[] PRODUCT_CODE_REPLY = {(byte) 0x8e, 0x00, 0x00, 0x00, (byte) 0xa6, 0x00};

    private final Sim sim = Sim.logix();

    private LogixDriver openPlc() {
        LogixDriver plc = new LogixDriver(sim.address);
        plc.open();
        return plc;
    }

    private static List<Object> values(List<Tag> tags) {
        return tags.stream().map(Tag::value).collect(Collectors.toList());
    }

    @Test
    void openConnectsAndDisconnectReopens() {
        try (LogixDriver plc = new LogixDriver(sim.address)) {
            assertFalse(plc.isConnected());
            plc.open();
            assertTrue(plc.isConnected());
            plc.disconnect();
            assertFalse(plc.isConnected());
            plc.open();
            assertTrue(plc.isConnected());
        }
    }

    @Test
    void readAtomicTagsReturnsTypedValues() {
        try (LogixDriver plc = openPlc()) {
            List<Tag> r = plc.read("dint1", "sint1", "lint1", "ulint1", "real1", "lreal1");
            assertEquals(6, r.size());
            r.forEach(t -> assertTrue(t.isOk(), t::toString));
            // other tests write dint1
            assertEquals(new Tag("dint1", r.get(0).value(), "DINT", null), r.get(0));
            assertInstanceOf(Long.class, r.get(0).value());
            assertInstanceOf(Long.class, r.get(1).value());
            assertInstanceOf(Long.class, r.get(2).value());
            assertEquals("ULINT", r.get(3).dataType());
            assertInstanceOf(Double.class, r.get(4).value());
            assertInstanceOf(Double.class, r.get(5).value());
        }
    }

    @Test
    void writeAtomicThenReadBack() {
        try (LogixDriver plc = openPlc()) {
            assertTrue(plc.write("dint1", 1234).isOk());
            assertTrue(plc.write("real1", 0.5f).isOk());
            assertTrue(plc.write("lint1", -9000000000L).isOk());
            assertTrue(plc.write("lreal1", 2.0).isOk()); // a whole double still goes out as a float
            assertEquals(1234L, plc.read("dint1").value());
            assertEquals(0.5, plc.read("real1").value());
            assertEquals(-9000000000L, plc.read("lint1").value());
            assertEquals(2.0, plc.read("lreal1").value());

            List<Tag> batch = plc.write(Map.entry("dint1", 7), Map.entry("int1", (short) -1234));
            batch.forEach(t -> assertTrue(t.isOk(), t::toString));
            assertEquals(List.of("dint1", "int1"), batch.stream().map(Tag::name).collect(Collectors.toList()));
        }
    }

    @Test
    void arraysReadAsListsAndWriteFromArraysOrLists() {
        try (LogixDriver plc = openPlc()) {
            Tag t = plc.read("dint_ary[1]{3}");
            assertTrue(t.isOk(), t::toString);
            assertEquals(3, t.listValue().size());
            assertTrue(plc.write("dint_ary[0]{2}", new int[] {7, 8}).isOk());
            assertEquals(List.of(7L, 8L), plc.read("dint_ary[0]{2}").value());
            assertTrue(plc.write("dint_ary[0]{2}", List.of(9, 10)).isOk());
            assertEquals(List.of(9L, 10L), plc.read("dint_ary[0]{2}").value());
            assertEquals(5, plc.read("real_ary{5}").listValue().size());
        }
    }

    @Test
    void structsReadAsOrderedMapsAndWriteFromMaps() {
        try (LogixDriver plc = openPlc()) {
            Tag t = plc.read("udt1");
            assertEquals("AtomicUDT", t.dataType());
            assertEquals(List.of("bool", "sint", "int", "dint", "lint", "real"), List.copyOf(t.mapValue().keySet()));

            Map<String, Object> s = new LinkedHashMap<>();
            s.put("bool", false);
            s.put("sint", 1);
            s.put("int", 2);
            s.put("dint", 3);
            s.put("lint", 4);
            s.put("real", 0.25);
            assertTrue(plc.write("udt1", s).isOk());
            assertEquals(0.25, plc.read("udt1.real").value());
            assertEquals(3L, plc.read("udt1.dint").value());
            assertEquals(5000L, plc.read("timer1.PRE").value());
        }
    }

    @Test
    void stringsAndBits() {
        try (LogixDriver plc = openPlc()) {
            assertEquals("Hello Logix", plc.read("str1").value());
            assertTrue(plc.write("str20", "hi there").isOk());
            assertEquals("hi there", plc.read("str20").stringValue());
            Tag tooLong = plc.write("str20", "x".repeat(30));
            assertFalse(tooLong.isOk());
            assertEquals(ErrorKind.BAD_VALUE, tooLong.error().kind());

            assertEquals(true, plc.read("bool1").value());
            assertTrue(plc.write("dint_ary[5].3", true).isOk());
            assertTrue(plc.read("dint_ary[5].3").booleanValue());
            assertTrue(plc.write("dint_ary[5].3", false).isOk());
            assertFalse(plc.read("dint_ary[5].3").booleanValue());
        }
    }

    @Test
    void perTagErrorsAreDataWithAnErrorKind() {
        try (LogixDriver plc = openPlc()) {
            List<Tag> r = plc.read("no_such_tag", "int1");
            assertFalse(r.get(0).isOk());
            assertEquals(ErrorKind.NOT_FOUND, r.get(0).error().kind());
            assertFalse(r.get(0).error().message().isEmpty());
            assertNull(r.get(0).value());
            assertThrows(IllegalStateException.class, () -> r.get(0).longValue());
            assertTrue(r.get(1).isOk());
            assertEquals(ErrorKind.BAD_VALUE, plc.write("sint1", 1000).error().kind());
        }
    }

    @Test
    void wholeCallFailuresThrowTypedExceptions() {
        assertThrows(InvalidArgumentException.class,
            () -> new LogixDriver("127.0.0.1", new LogixOptions().connectionSize(-5)));
        try (LogixDriver refused = new LogixDriver("127.0.0.1:1",
            new LogixOptions().socketTimeout(Duration.ofSeconds(1)))) {
            CommException e = assertThrows(CommException.class, refused::open);
            assertEquals(Status.COMM, e.status());
            assertFalse(e.getMessage().isEmpty());
        }
        try (LogixDriver plc = new LogixDriver(sim.address)) {
            assertThrows(IllegalArgumentException.class, () -> plc.write("dint1", new Object()));
        }
    }

    @Test
    void tagsTagListInfoAndDataTypes() {
        try (LogixDriver plc = openPlc()) {
            assertEquals("DINT", ((Map<?, ?>) plc.tags().get("dint1")).get("data_type"));
            assertFalse(plc.tagList().isEmpty());
            assertEquals("1756-SIM/A", plc.info().get("product_name"));
            assertEquals("DINT", plc.tagInfo("udt1.dint").get("data_type"));
            assertTrue(plc.dataTypes().containsKey("AtomicUDT"));
        }
    }

    @Test
    void tagListTakesProgramCacheAndNamespaceFilter() {
        try (LogixDriver plc = openPlc()) {
            List<Object> program = plc.tagList("MainProgram", false, null);
            assertFalse(program.isEmpty());
            program.forEach(t -> assertTrue(((String) ((Map<?, ?>) t).get("tag_name")).startsWith("Program:MainProgram.")));
            assertTrue(plc.tags().containsKey("dint1"));

            List<Object> filtered = plc.tagList(null, false, "dint");
            assertFalse(filtered.isEmpty());
            filtered.forEach(t -> assertTrue(((String) ((Map<?, ?>) t).get("tag_name")).startsWith("dint")));

            plc.tagList("MainProgram", true, null);
            assertFalse(plc.tags().isEmpty());
            plc.tags().keySet().forEach(k -> assertTrue(k.startsWith("Program:MainProgram."), k));
        }
    }

    @Test
    void plcTimeRoundTripsAsAnInstant() {
        try (LogixDriver plc = openPlc()) {
            Instant when = Instant.parse("2023-11-14T22:13:20Z");
            assertTrue(plc.setPlcTime(when).isOk());
            Tag t = plc.getPlcTime();
            assertTrue(t.isOk(), t::toString);
            assertFalse(((Instant) t.value()).isBefore(when));
        }
    }

    @Test
    void genericMessageReturnsReplyBytes() {
        try (LogixDriver plc = openPlc()) {
            Tag t = plc.genericMessage(new CipMessage(0x0e, 1, 1).attribute(3).connected(false).name("product_code"));
            assertTrue(t.isOk(), t::toString);
            assertEquals("product_code", t.name());
            assertArrayEquals(new byte[] {(byte) 0xa6, 0x00}, (byte[]) t.value());
            assertEquals("1756-SIM/A", CipDriver.listIdentity(sim.address).get("product_name"));
        }
    }

    @Test
    void rawSendsReturnReplyFrames() {
        try (LogixDriver plc = openPlc(); SlcDriver slc = new SlcDriver(Sim.slc().address)) {
            byte[] u = plc.sendUnconnected(PRODUCT_CODE_REQUEST);
            assertEquals(0x6f, u[0]); // SendRRData
            assertTrue(endsWithReply(u));
            byte[] c = plc.sendConnected(PRODUCT_CODE_REQUEST);
            assertEquals(0x70, c[0]); // SendUnitData
            assertTrue(endsWithReply(c));
            slc.open();
            assertEquals(0x6f, slc.sendUnconnected(PRODUCT_CODE_REQUEST)[0]);
            plc.disconnect();
            assertThrows(CommException.class, () -> plc.sendUnconnected(PRODUCT_CODE_REQUEST));
        }
    }

    private static boolean endsWithReply(byte[] frame) {
        return Arrays.equals(Arrays.copyOfRange(frame, frame.length - PRODUCT_CODE_REPLY.length, frame.length),
            PRODUCT_CODE_REPLY);
    }

    @Test
    void connectionSizeChangesOnlyWhileClosed() {
        try (LogixDriver plc = new LogixDriver(sim.address)) {
            assertEquals(4000, plc.getConnectionSize());
            plc.setConnectionSize(500);
            assertEquals(500, plc.getConnectionSize());
            assertThrows(IllegalArgumentException.class, () -> plc.setConnectionSize(0));
            assertThrows(IllegalArgumentException.class, () -> plc.setConnectionSize(65536));
            plc.open();
            assertEquals(2000, plc.read("big_ary{2000}").listValue().size());
            assertThrows(RequestException.class, () -> plc.setConnectionSize(4000));
            plc.disconnect();
            plc.setConnectionSize(4000);
            assertEquals(4000, plc.getConnectionSize());
        }
    }

    @Test
    void socketTimeoutIsSetOnOpenAndClosedDrivers() {
        try (SlcDriver slc = new SlcDriver(Sim.slc().address, new CipOptions().socketTimeout(Duration.ofSeconds(3)))) {
            assertEquals(Duration.ofSeconds(3), slc.getSocketTimeout());
            slc.setSocketTimeout(null);
            assertNull(slc.getSocketTimeout());
            assertThrows(IllegalArgumentException.class, () -> slc.setSocketTimeout(Duration.ZERO));
            slc.open();
            slc.setSocketTimeout(Duration.ofMillis(2500));
            assertEquals(Duration.ofMillis(2500), slc.getSocketTimeout());
            assertTrue(slc.read("N7:0").isOk());
        }
    }

    @Test
    void plcNameInfoModuleTagTableAndDescriptions() {
        try (LogixDriver plc = openPlc()) {
            assertEquals("SimPLC", plc.getPlcName());
            assertEquals("REMOTE RUN", plc.getPlcInfo().get("keyswitch"));
            assertEquals("1756-EN2T/D", plc.getModuleInfo(1).get("product_name"));
            assertEquals(5, plc.tagTableVersion().size());
            assertFalse(plc.checkTagTable());
            assertEquals("dint1.@Description", plc.getTagDescription("dint1").name());
            assertEquals(2, plc.getTagDescriptions("dint1", "int1").size());
            List<String> tags = List.of("udt1.dint", "udt1.real");
            assertEquals(plc.read("udt1.dint", "udt1.real"), plc.readPlanned(tags));
            assertEquals(plc.read("udt1.dint", "udt1.real"), plc.readPlanned(tags, "udt1"));
            assertNotNull(plc.authenticateMetadata());
        }
    }

    @Test
    void authenticateMetadataWithCallerCredentials() throws Exception {
        Map<?, ?> fixture = (Map<?, ?>) Json.parse(Files.readString(
            Sim.REPO.resolve("crates/ciplink/tests/fixtures/logix_descriptions.json")));
        Map<?, ?> creds = (Map<?, ?>) fixture.get("credentials");
        byte[] cert = hex((String) creds.get("certificate"));
        byte[] key = hex((String) creds.get("key"));
        try (LogixDriver plc = openPlc()) {
            Tag t = plc.authenticateMetadata(cert, key);
            assertTrue(t.isOk(), t::toString);
            assertEquals("metadata_authentication", t.name());
            assertEquals(true, t.value());
            assertTrue(plc.authenticateMetadata().isOk());
            assertThrows(RequestException.class, () -> plc.authenticateMetadata(cert, Arrays.copyOf(key, 10)));
            assertThrows(RequestException.class, () -> plc.authenticateMetadata(new byte[0], new byte[0]));
        }
    }

    private static byte[] hex(String s) {
        byte[] out = new byte[s.length() / 2];
        for (int i = 0; i < out.length; i++) {
            out[i] = (byte) Integer.parseInt(s.substring(2 * i, 2 * i + 2), 16);
        }
        return out;
    }

    @Test
    void cipDriverHasNoTagReadsOrSessionFeatures() {
        try (CipDriver cip = new CipDriver(sim.address)) {
            cip.open();
            assertThrows(UnsupportedException.class, () -> cip.read("dint1"));
            assertThrows(UnsupportedException.class, () -> cip.subscribe(List.of("uint1"), Duration.ofSeconds(1)));
            assertThrows(UnsupportedException.class, () -> cip.addConnectionListener(e -> { }));
            assertThrows(UnsupportedException.class, cip::stats);
            UnsupportedException e = (UnsupportedException) cip.readAsync("dint1").handle((r, x) -> x).join();
            assertEquals(Status.UNSUPPORTED, e.status());
        }
    }

    @Test
    void oneDriverServesSeveralThreads() throws Exception {
        try (LogixDriver plc = openPlc()) {
            List<CompletableFuture<Boolean>> workers = new ArrayList<>();
            for (int i = 0; i < 4; i++) {
                workers.add(CompletableFuture.supplyAsync(() -> {
                    for (int j = 0; j < 20; j++) {
                        if (!Long.valueOf(-1234L).equals(plc.read("int1").value())) {
                            return false;
                        }
                    }
                    return true;
                }));
            }
            for (CompletableFuture<Boolean> w : workers) {
                assertTrue(w.get());
            }
            assertEquals(2, plc.readAsync("int1", "dint1").get().size());
        }
    }

    @Test
    void closeFreesAndLaterCallsThrow() {
        LogixDriver plc = openPlc();
        plc.close();
        assertFalse(plc.isConnected());
        assertEquals(ConnectionState.CLOSED, plc.getConnectionState());
        assertThrows(IllegalStateException.class, () -> plc.read("dint1"));
        assertThrows(IllegalStateException.class, plc::open);
        plc.close(); // twice is fine
        assertFalse(Ciplink.version().isEmpty());
    }

    @Test
    void slcReadsWritesAndFileInfo() {
        try (SlcDriver slc = new SlcDriver(Sim.slc().address)) {
            slc.open();
            assertTrue(slc.write("N7:1", 42).isOk());
            assertEquals(42L, slc.read("N7:1").value());
            assertEquals(2, slc.read("N7:0{2}").listValue().size());
            assertFalse(slc.read("N99:0").isOk());
            assertEquals("1747-L552", slc.getProcessorType());
            assertTrue(((Number) ((Map<?, ?>) slc.getFileDirectory().get("N7")).get("elements")).longValue() > 0);
            assertEquals(2, slc.getDatalogQueue(2, 1).size());
            assertNotNull(slc.getModuleInfo(0));
        }
    }

    @Test
    void browsingListsPortsSlotsAndTheDevicesOnTheNetwork() {
        try (CipDriver cip = new CipDriver(sim.address)) {
            cip.open();
            assertEquals("1756-SIM/A", cip.getIdentity().get("product_name"));
            assertEquals("1756-EN2T/D", cip.getIdentity("bp/1").get("product_name"));
            assertNull(cip.getApp()); // a controller is no ciplink device
            List<Object> ports = cip.getPorts();
            Map<?, ?> backplane = (Map<?, ?>) ports.get(0);
            assertEquals("Backplane", backplane.get("type_name"));
            assertEquals(10, ((List<?>) backplane.get("nodes")).size());
            Map<?, ?> enet = (Map<?, ?>) ports.get(1);
            assertEquals("EtherNet/IP", enet.get("type_name"));
            assertEquals("192.168.1.10", enet.get("ip"));

            List<Object> slots = cip.browsePort("", 1, List.of("1", "2", "3"), 2);
            assertEquals("1/1", ((Map<?, ?>) slots.get(0)).get("route"));
            assertEquals("1756-IB16/A", ((Map<?, ?>) ((Map<?, ?>) slots.get(1)).get("identity")).get("product_name"));
            assertNull(((Map<?, ?>) slots.get(2)).get("identity"));
            assertNotNull(((Map<?, ?>) slots.get(2)).get("error"));

            List<Object> subnet = cip.browsePort("", 2);
            assertEquals(254, subnet.size());
            assertEquals(List.of("2/192.168.1.20"), subnet.stream().map(n -> (Map<?, ?>) n)
                .filter(n -> n.get("identity") != null).map(n -> n.get("route")).collect(Collectors.toList()));
        }
    }

    @Test
    void aScanCallsBackUntilToldToStopAndRethrows() {
        try (LogixDriver plc = openPlc()) {
            int[] seen = {0};
            String[] first = {null};
            plc.scanPort("", 2, node -> {
                seen[0]++;
                Object identity = node.get("identity");
                first[0] = identity == null ? null : (String) ((Map<?, ?>) identity).get("product_name");
                return first[0] == null;
            }, null, 4);
            assertEquals("1734-AENTR/C", first[0]);
            assertTrue(seen[0] < 254);
            IllegalStateException e = assertThrows(IllegalStateException.class, () -> plc.scanPort("", 1, node -> {
                throw new IllegalStateException("stop");
            }));
            assertEquals("stop", e.getMessage());
        }
    }

    @Test
    void valuesOfLongLists() {
        try (LogixDriver plc = openPlc()) {
            plc.write(Map.entry("uint1", 11), Map.entry("usint1", 22));
            assertEquals(List.of(11L, 22L), values(plc.read(List.of("uint1", "usint1"))));
        }
    }
}
