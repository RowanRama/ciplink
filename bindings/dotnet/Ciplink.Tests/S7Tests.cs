using System.Collections.Concurrent;
using System.Diagnostics;
using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

namespace Ciplink.Tests;

/// <summary>Runs tools/sim/example_s7.json (a classic S7 CPU) for the whole test run.</summary>
public sealed class S7ClassicSimulator : IDisposable
{
    private readonly Process _process;
    private readonly object _commandLock = new();

    public S7ClassicSimulator()
    {
        string repo = AppContext.BaseDirectory;
        while (!File.Exists(Path.Combine(repo, "tools", "sim", "example_s7.json")))
        {
            repo = Path.GetDirectoryName(repo) ?? throw new InvalidOperationException("repository root not found");
        }
        using (var build = Process.Start(new ProcessStartInfo("cargo", "build -p ciplink-sim") { WorkingDirectory = repo, UseShellExecute = false })!)
        {
            build.WaitForExit();
            if (build.ExitCode != 0) throw new InvalidOperationException("cargo build -p ciplink-sim failed");
        }
        string exe = Path.Combine(repo, "target", "debug", OperatingSystem.IsWindows() ? "ciplink-sim.exe" : "ciplink-sim");
        string config = Path.Combine(repo, "tools", "sim", "example_s7.json");
        _process = Process.Start(new ProcessStartInfo(exe, $"--config \"{config}\" --port 0")
        {
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardInput = true,
        })!;
        string? line = _process.StandardOutput.ReadLine();
        Match m = Regex.Match(line ?? "", @"listening on (\S+)");
        if (!m.Success) throw new InvalidOperationException($"simulator did not start: '{line}'");
        Address = m.Groups[1].Value;
    }

    /// <summary>"127.0.0.1:PORT" of the simulator.</summary>
    public string Address { get; }

    /// <summary>Sends one command on the simulator's standard input and returns its "ok" result.</summary>
    public JsonNode? Command(string json)
    {
        lock (_commandLock)
        {
            _process.StandardInput.WriteLine(json);
            _process.StandardInput.Flush();
            string answer = _process.StandardOutput.ReadLine() ?? throw new InvalidOperationException("simulator exited");
            JsonObject o = JsonNode.Parse(answer)!.AsObject();
            if (o.TryGetPropertyValue("error", out JsonNode? error)) throw new InvalidOperationException($"simulator {json}: {error}");
            return o["ok"];
        }
    }

    public void Dispose()
    {
        try
        {
            _process.Kill(entireProcessTree: true);
        }
        catch (InvalidOperationException)
        {
            // already exited
        }
        _process.Dispose();
    }
}

[CollectionDefinition("s7")]
public sealed class S7Collection : ICollectionFixture<S7ClassicSimulator> { }

/// <summary>S7Driver against the classic S7 simulator: addresses, values checked against its raw bytes, CPU info, sessions.</summary>
[Collection("s7")]
public sealed class S7Tests
{
    private static readonly TimeSpan Long = TimeSpan.FromSeconds(10);

    private readonly S7ClassicSimulator _sim;

    public S7Tests(S7ClassicSimulator sim) => _sim = sim;

    private static void WaitFor(Func<bool> condition, string what)
    {
        DateTime end = DateTime.UtcNow + Long;
        while (!condition())
        {
            Assert.True(DateTime.UtcNow < end, "timed out waiting for " + what);
            Thread.Sleep(10);
        }
    }

    [Fact]
    public void Reads_and_writes_addresses()
    {
        using var plc = new S7Driver(_sim.Address);
        Assert.Equal(0, plc.PduSize);
        plc.Open();
        Assert.True(plc.Connected);
        Assert.Equal(480, plc.PduSize);
        IReadOnlyList<Tag> r = plc.Read("DB1.DBD0:REAL", "DB1.DBW4:INT", "DB1.DBB6:STRING[10]", "MW10", "I0.1", "DB9.DBW0");
        Assert.Equal(1.5, Convert.ToDouble(r[0].Value));
        Assert.Equal("REAL", r[0].DataType);
        Assert.Equal(-300L, Convert.ToInt64(r[1].Value));
        Assert.Equal("abc", r[2].Value);
        Assert.Equal(7L, Convert.ToInt64(r[3].Value));
        Assert.Equal("WORD", r[3].DataType);
        Assert.Equal(true, r[4].Value);
        Assert.Equal("not_found", r[5].ErrorKind);

        IReadOnlyList<Tag> w = plc.Write(("DB1.DBW200:INT", -2), ("MW50", "x"));
        Assert.Null(w[0].Error);
        Assert.Equal("bad_value", w[1].ErrorKind);
        JsonArray bytes = _sim.Command("{\"cmd\": \"bytes\", \"area\": \"DB\", \"db\": 1, \"start\": 200, \"count\": 2}")!.AsArray();
        Assert.Equal(new long[] { 0xFF, 0xFE }, bytes.Select(b => (long)b!).ToArray());

        JsonObject cpu = plc.GetPlcInfo();
        Assert.Equal("6ES7 000-0SIM0-0AB0", (string)cpu["order_number"]!);
        Assert.Equal("V3.2.6", (string)cpu["firmware"]!);
        Assert.Equal(480, (int)cpu["pdu_size"]!);
        Assert.Equal(TimeSpan.FromSeconds(5), plc.SocketTimeout);
        Assert.Equal(CiplinkStatus.Unsupported, Assert.Throws<CiplinkException>(() => plc.GetIdentity()).Status);
        Assert.Equal(CiplinkStatus.Request,
            Assert.Throws<CiplinkException>(() => new S7Driver(_sim.Address, new S7Options { Slot = 40 })).Status);
    }

    [Fact]
    public async Task Async_subscriptions_and_reconnect_events()
    {
        var events = new ConcurrentQueue<ConnectionEventArgs>();
        using var plc = new S7Driver(_sim.Address, new S7Options { ReconnectMin = TimeSpan.FromMilliseconds(50) });
        plc.ConnectionChanged += (_, e) => events.Enqueue(e);
        plc.Open();

        Task<IReadOnlyList<Tag>> read = plc.ReadAsync("MW10");
        Task<IReadOnlyList<Tag>> write = plc.WriteAsync(("MW60", 5));
        Assert.Equal(7L, Convert.ToInt64((await read)[0].Value));
        Assert.Null((await write)[0].Error);

        var seen = new ConcurrentQueue<long>();
        using (Subscription sub = plc.Subscribe(new[] { "MW60" }, TimeSpan.FromMilliseconds(50),
            changed: changes => { foreach (Tag t in changes) if (t.Error is null) seen.Enqueue(Convert.ToInt64(t.Value)); }))
        {
            WaitFor(() => seen.Contains(5), "the first value");
            _sim.Command("{\"cmd\": \"set_bytes\", \"area\": \"M\", \"start\": 60, \"values\": [0, 6]}");
            WaitFor(() => seen.Contains(6), "the change");
        }

        _sim.Command("{\"cmd\": \"fault\", \"fault\": {\"close_connections\": true}}");
        // the next request finds the link gone; the driver reconnects in the background
        try
        {
            plc.Read("MW10");
        }
        catch (CiplinkException)
        {
        }
        WaitFor(() => events.Count(e => e.Event == "connected") >= 2, "the reconnect");
        Assert.Contains(events, e => e.Event == "disconnected");
        Assert.Equal(ConnectionState.Connected, plc.ConnectionState);
        Assert.Equal(6L, Convert.ToInt64(plc.Read("MW60").Value));
    }
}
