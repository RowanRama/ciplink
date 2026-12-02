package io.github.rowanrama.ciplink;

import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.io.UncheckedIOException;
import java.io.Writer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.function.BooleanSupplier;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * A ciplink-sim process, as the C# tests run them: {@code cargo build -p ciplink-sim} once, then one simulator per
 * config on a free port for the whole test run (killed when the JVM exits). Never a real device.
 */
final class Sim {
    static final Duration LONG = Duration.ofSeconds(10);
    static final Path REPO = findRepo();

    private static boolean built;

    private final Process process;
    private final BufferedReader out;
    private final Writer in;
    /** The address the simulator printed: "127.0.0.1:PORT". */
    final String address;
    /** The lines it printed after "listening on" at start (the S7comm-plus fingerprint, the OPC UA endpoint). */
    final List<String> banner = new ArrayList<>();

    private Sim(String config, int extraLines, String... args) {
        build();
        String exe = REPO.resolve("target").resolve("debug")
            .resolve(System.getProperty("os.name").startsWith("Windows") ? "ciplink-sim.exe" : "ciplink-sim").toString();
        List<String> command = new ArrayList<>(List.of(exe, "--config", REPO.resolve("tools/sim").resolve(config).toString(),
            "--port", "0"));
        command.addAll(List.of(args));
        try {
            process = new ProcessBuilder(command).redirectError(ProcessBuilder.Redirect.INHERIT).start();
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
        Runtime.getRuntime().addShutdownHook(new Thread(process::destroyForcibly));
        out = new BufferedReader(new InputStreamReader(process.getInputStream(), StandardCharsets.UTF_8));
        in = new OutputStreamWriter(process.getOutputStream(), StandardCharsets.UTF_8);
        String line = readLine();
        Matcher m = Pattern.compile("listening on (\\S+)").matcher(line == null ? "" : line);
        if (!m.find()) {
            throw new IllegalStateException("simulator did not start: '" + line + "'");
        }
        address = m.group(1);
        for (int i = 0; i < extraLines; i++) {
            banner.add(readLine());
        }
    }

    private String readLine() {
        try {
            return out.readLine();
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }

    private static synchronized void build() {
        if (built) {
            return;
        }
        try {
            Process p = new ProcessBuilder("cargo", "build", "-p", "ciplink-sim").directory(REPO.toFile()).inheritIO()
                .start();
            if (p.waitFor() != 0) {
                throw new IllegalStateException("cargo build -p ciplink-sim failed");
            }
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new IllegalStateException(e);
        }
        built = true;
    }

    private static Path findRepo() {
        for (Path dir = Paths.get("").toAbsolutePath(); dir != null; dir = dir.getParent()) {
            if (Files.exists(dir.resolve("Cargo.toml")) && Files.isDirectory(dir.resolve("tools/sim"))) {
                return dir;
            }
        }
        throw new IllegalStateException("repository root (Cargo.toml + tools/sim) not found");
    }

    /**
     * Sends one command on the simulator's standard input (see crates/ciplink-sim/src/main.rs), such as
     * {@code {"cmd": "requests"}}, and returns its "ok" result; throws on an "error" answer.
     */
    synchronized Object command(String json) {
        try {
            in.write(json + "\n");
            in.flush();
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
        String line = readLine();
        if (line == null) {
            throw new IllegalStateException("simulator exited");
        }
        Map<?, ?> answer = (Map<?, ?>) Json.parse(line);
        if (answer.containsKey("error")) {
            throw new IllegalStateException("simulator " + json + ": " + answer.get("error"));
        }
        return answer.get("ok");
    }

    /** The number of requests the simulator has received. */
    long requests() {
        return ((Number) command("{\"cmd\": \"requests\"}")).longValue();
    }

    private static Sim logix;
    private static Sim slc;
    private static Sim modbusTcp;
    private static Sim modbusRtu;
    private static Sim s7;
    private static Sim s7plus;
    private static Sim opcua;

    static synchronized Sim logix() {
        if (logix == null) {
            logix = new Sim("example_controller.json", 0);
        }
        return logix;
    }

    static synchronized Sim slc() {
        if (slc == null) {
            slc = new Sim("example_slc.json", 0);
        }
        return slc;
    }

    static synchronized Sim modbusTcp() {
        if (modbusTcp == null) {
            modbusTcp = new Sim("example_modbus.json", 0, "--framing", "mbap");
        }
        return modbusTcp;
    }

    static synchronized Sim modbusRtu() {
        if (modbusRtu == null) {
            modbusRtu = new Sim("example_modbus.json", 0, "--framing", "rtu");
        }
        return modbusRtu;
    }

    static synchronized Sim s7() {
        if (s7 == null) {
            s7 = new Sim("example_s7.json", 0);
        }
        return s7;
    }

    static synchronized Sim s7plus() {
        if (s7plus == null) {
            s7plus = new Sim("example_s7plus.json", 1);
        }
        return s7plus;
    }

    static synchronized Sim opcua() {
        if (opcua == null) {
            opcua = new Sim("example_opcua.json", 2);
        }
        return opcua;
    }

    /** Polls {@code condition} every 10 ms until it holds, failing after {@link #LONG}. */
    static void waitFor(BooleanSupplier condition, String what) {
        long end = System.nanoTime() + LONG.toNanos();
        while (!condition.getAsBoolean()) {
            assertTrue(System.nanoTime() < end, "timed out waiting for " + what);
            try {
                Thread.sleep(10);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                throw new IllegalStateException(e);
            }
        }
    }
}
