using System.Collections.Concurrent;
using System.Diagnostics;
using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

namespace Ciplink.Tests;

/// <summary>Runs tools/sim/example_opcua.json (an OPC UA server) for the whole test run.</summary>
public sealed class OpcUaSimulator : IDisposable
{
    private readonly Process _process;
    private readonly object _commandLock = new();

    public OpcUaSimulator()
    {
        string repo = AppContext.BaseDirectory;
        while (!File.Exists(Path.Combine(repo, "tools", "sim", "example_opcua.json")))
        {
            repo = Path.GetDirectoryName(repo) ?? throw new InvalidOperationException("repository root not found");
        }
        using (var build = Process.Start(new ProcessStartInfo("cargo", "build -p ciplink-sim") { WorkingDirectory = repo, UseShellExecute = false })!)
        {
            build.WaitForExit();
            if (build.ExitCode != 0) throw new InvalidOperationException("cargo build -p ciplink-sim failed");
        }
        string exe = Path.Combine(repo, "target", "debug", OperatingSystem.IsWindows() ? "ciplink-sim.exe" : "ciplink-sim");
        string config = Path.Combine(repo, "tools", "sim", "example_opcua.json");
        _process = Process.Start(new ProcessStartInfo(exe, $"--config \"{config}\" --port 0")
        {
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardInput = true,
        })!;
        string? line = _process.StandardOutput.ReadLine();
        if (!Regex.IsMatch(line ?? "", @"listening on \S+")) throw new InvalidOperationException($"simulator did not start: '{line}'");
        Url = Regex.Match(_process.StandardOutput.ReadLine() ?? "", @"endpoint (\S+)").Groups[1].Value;
        Namespace = int.Parse(Regex.Match(_process.StandardOutput.ReadLine() ?? "", @"namespace (\d+)").Groups[1].Value);
    }

    /// <summary>"opc.tcp://127.0.0.1:PORT/" of the simulator.</summary>
    public string Url { get; }

    /// <summary>The namespace index of the simulator's variables.</summary>
    public int Namespace { get; }

    /// <summary>The NodeId of a variable, "ns=2;s=Line1.Speed".</summary>
    public string Node(string name) => $"ns={Namespace};s={name}";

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

[CollectionDefinition("opcua")]
public sealed class OpcUaCollection : ICollectionFixture<OpcUaSimulator> { }

/// <summary>OpcUaDriver against the OPC UA simulator: reads, writes, browse, identities, security, subscriptions.</summary>
[Collection("opcua")]
public sealed class OpcUaTests
{
    private static readonly TimeSpan Long = TimeSpan.FromSeconds(10);

    private readonly OpcUaSimulator _sim;

    public OpcUaTests(OpcUaSimulator sim) => _sim = sim;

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
    public void Reads_writes_and_browses()
    {
        using var ua = new OpcUaDriver(_sim.Url, new OpcUaOptions { Timeout = TimeSpan.FromSeconds(5) });
        ua.Open();
        Assert.True(ua.Connected);
        IReadOnlyList<Tag> r = ua.Read(_sim.Node("Line1.Speed"), _sim.Node("Line1.Stamp"), _sim.Node("No.Such"), "bad id");
        Assert.IsType<double>(r[0].Value); // the other tests of the collection change it
        Assert.Equal("Double", r[0].DataType);
        Assert.StartsWith("2026-11-18T16:34:46", (string)r[1].Value!);
        Assert.Equal("DateTime", r[1].DataType);
        Assert.Equal("not_found", r[2].ErrorKind);
        Assert.Equal("bad_request", r[3].ErrorKind);

        Assert.Null(ua.Write(_sim.Node("Line1.Name"), "Mix9").Error);
        Assert.Equal("Mix9", ua.Read(_sim.Node("Line1.Name")).Value);
        IReadOnlyList<Tag> w = ua.Write((_sim.Node("Line1.Count"), 41), (_sim.Node("Line1.Locked"), 1));
        Assert.Null(w[0].Error);
        Assert.Equal("access", w[1].ErrorKind);
        Assert.Equal(41L, (long)_sim.Command("{\"cmd\": \"value\", \"name\": \"Line1.Count\"}")!);

        JsonArray children = ua.Browse(_sim.Node("Line1"));
        JsonNode speed = children.First(n => (string)n!["browse_name"]! == "Speed")!;
        Assert.Equal(_sim.Node("Line1.Speed"), (string)speed["node_id"]!);
        Assert.Equal("Double", (string)speed["data_type"]!);
        Assert.Contains(ua.Browse(), n => (string)n!["node_id"]! == _sim.Node("Line1"));

        Assert.Equal(CiplinkStatus.Unsupported, Assert.Throws<CiplinkException>(() => ua.ConnectionSize).Status);
        Assert.Equal(CiplinkStatus.Request, Assert.Throws<CiplinkException>(() => new OpcUaDriver("192.0.2.1:4840")).Status);
    }

    [Fact]
    public void Identities_and_a_signed_encrypted_channel()
    {
        using var ua = new OpcUaDriver(_sim.Url, new OpcUaOptions
        {
            SecurityPolicy = "Basic256Sha256",
            SecurityMode = "SignAndEncrypt",
            Username = "operator",
            Password = "secret",
            TrustServerCerts = true, // the simulator's self-signed certificate
        });
        ua.Open();
        Assert.Equal(true, ua.Read(_sim.Node("Line1.Running")).Value);
        using var wrong = new OpcUaDriver(_sim.Url, new OpcUaOptions { Username = "operator", Password = "nope", Reconnect = false });
        Assert.Equal(CiplinkStatus.Comm, Assert.Throws<CiplinkException>(wrong.Open).Status);
    }

    [Fact]
    public async Task Async_calls_and_subscriptions()
    {
        using var ua = new OpcUaDriver(_sim.Url);
        ua.Open();
        string recipe = _sim.Node("Line1.Recipe");
        Assert.Null((await ua.WriteAsync((recipe, new long[] { 4, 5, 6 })))[0].Error);
        Assert.Equal("Int16[3]", (await ua.ReadAsync(recipe))[0].DataType);

        var seen = new ConcurrentQueue<double>();
        using (Subscription sub = ua.Subscribe(new[] { _sim.Node("Line1.Speed") }, TimeSpan.FromMilliseconds(50),
            changed: changes => { foreach (Tag t in changes) if (t.Error is null) seen.Enqueue(Convert.ToDouble(t.Value)); }))
        {
            ua.Write(_sim.Node("Line1.Speed"), 2.5);
            WaitFor(() => seen.Contains(2.5), "the first value");
            _sim.Command("{\"cmd\": \"set\", \"name\": \"Line1.Speed\", \"value\": 3.5}");
            WaitFor(() => seen.Contains(3.5), "the change");
        }
        Assert.Equal(ConnectionState.Connected, ua.ConnectionState);
        Assert.True(ua.Stats().Requests > 0);
    }
}
