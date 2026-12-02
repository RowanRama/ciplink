package io.github.rowanrama.ciplink;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.math.BigInteger;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;

/** The value JSON of the C ABI (docs/dev/json-shapes.md), and the parsing of results and events. */
class JsonTest {
    @Test
    void jsonRoundTripsEveryValueForm() {
        Map<String, Object> v = new LinkedHashMap<>();
        v.put("a", -5L);
        v.put("b", Arrays.asList(true, 1.5, "x\"\n", null));
        v.put("c", new byte[] {0x00, (byte) 0xab});
        v.put("d", new BigInteger("18446744073709551615"));
        v.put("e", Double.NaN);
        v.put("f", Double.NEGATIVE_INFINITY);
        v.put("g", Long.MIN_VALUE);
        v.put("h", 2.0);
        v.put("i", new int[] {1, 2});
        String json = Json.write(v);
        assertTrue(json.contains("{\"$bytes\":\"00ab\"}"), json);
        assertTrue(json.contains("\"h\":2.0"), json);
        Map<?, ?> back = (Map<?, ?>) Json.parse(json);
        assertEquals(List.copyOf(v.keySet()), List.copyOf(back.keySet()));
        assertEquals(-5L, back.get("a"));
        assertEquals(Arrays.asList(true, 1.5, "x\"\n", null), back.get("b"));
        assertArrayEquals(new byte[] {0x00, (byte) 0xab}, (byte[]) back.get("c"));
        assertEquals(new BigInteger("18446744073709551615"), back.get("d"));
        assertTrue(Double.isNaN((Double) back.get("e")));
        assertEquals(Double.NEGATIVE_INFINITY, back.get("f"));
        assertEquals(Long.MIN_VALUE, back.get("g"));
        assertEquals(2.0, back.get("h"));
        assertEquals(List.of(1L, 2L), back.get("i"));
    }

    @Test
    void numbersWithAPointOrExponentAreDoubles() {
        assertInstanceOf(Double.class, Json.parse("2.0"));
        assertInstanceOf(Double.class, Json.parse("1e3"));
        assertInstanceOf(Long.class, Json.parse("2"));
        assertEquals("1.0E20", Json.write(1e20));
        assertEquals("0.1", Json.write(0.1f));
        assertEquals("\"\u00e9\\u0001\"", Json.write("\u00e9\u0001"));
        assertEquals("\u00e9", Json.parse("\"\\u00e9\""));
    }

    @Test
    void unsupportedTypesAreRejected() {
        assertThrows(IllegalArgumentException.class, () -> Json.write(new Object()));
        assertThrows(IllegalArgumentException.class, () -> Json.write(Map.of(1, 2)));
        assertThrows(IllegalArgumentException.class, () -> Json.parse("[1,"));
    }

    @Test
    void commKindsParseFromTheNativeJson() {
        Tag t = Tag.oneFromJson("{\"tag\":\"a\",\"value\":null,\"type\":null,\"error\":{\"message\":\"m\","
            + "\"kind\":\"comm\",\"status\":null,\"ext\":null,\"comm\":\"timeout\"}}");
        assertEquals(ErrorKind.COMM, t.error().kind());
        assertEquals(CommKind.TIMEOUT, t.error().commKind());
        Tag ok = Tag.oneFromJson("{\"tag\":\"a\",\"value\":1,\"type\":\"DINT\",\"error\":null}");
        assertNull(ok.error());
        assertEquals(1L, ok.longValue());
        ConnectionEvent e = ConnectionEvent.parse(
            "{\"event\":\"reconnecting\",\"attempt\":2,\"delay\":0.2,\"error\":\"x\",\"comm\":\"refused\"}");
        assertEquals(ConnectionEvent.Type.RECONNECTING, e.type());
        assertEquals(CommKind.REFUSED, e.commKind());
        assertEquals(2, e.attempt());
        assertEquals(200, e.delay().toMillis());
        assertNull(ConnectionEvent.parse("{\"event\":\"connected\"}").commKind());
        assertEquals(ErrorKind.OTHER, ErrorKind.fromName("something_new"));
        assertEquals(CommKind.OTHER, CommKind.fromName("something_new"));
    }

    @Test
    void statusesMapToExceptionClasses() {
        assertInstanceOf(CommException.class, CiplinkException.of(1, "m"));
        assertInstanceOf(DataException.class, CiplinkException.of(2, "m"));
        assertInstanceOf(ResponseException.class, CiplinkException.of(3, "m"));
        assertInstanceOf(RequestException.class, CiplinkException.of(4, "m"));
        assertInstanceOf(InvalidArgumentException.class, CiplinkException.of(5, "m"));
        assertInstanceOf(UnsupportedException.class, CiplinkException.of(6, "m"));
        assertEquals(Status.PANIC, CiplinkException.of(7, "m").status());
        assertEquals(Status.CANCELLED, CiplinkException.of(9, "m").status());
        assertInstanceOf(CommException.class, CiplinkException.of(9, "m"));
    }
}
