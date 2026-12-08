# Ciplink

Read and write tags on Allen-Bradley (EtherNet/IP), Siemens S7 and Modbus PLCs and OPC UA servers from .NET.

Ciplink is the .NET binding of [ciplink](https://github.com/RowanRama/ciplink), a fork of pycomm3 rebuilt on a
shared Rust core. The native library ships inside this package for Windows x64, Linux x64 and arm64, and macOS (Apple
Silicon and Intel), so there is nothing else to install.

- **Controllers:** ControlLogix, CompactLogix, GuardLogix and Micro800 (`LogixDriver`); SLC 500 and MicroLogix
  (`SlcDriver`); generic CIP messaging with any EtherNet/IP device (`CipDriver`); Siemens S7-1500 and S7-1200 over
  S7comm-plus with TLS, by TIA tag name (`S7PlusDriver`); Siemens S7-300/400, and S7-1200/1500 with PUT/GET, over
  classic S7comm by address (`S7Driver`); Modbus TCP, RTU and RTU over TCP (`ModbusDriver`); OPC UA servers
  (`OpcUaDriver`).
- **Tags:** atomic types, arrays, strings, UDTs (whole or by member), AOIs, bits and BOOL arrays. Many tags
  share each packet, and large values are fragmented automatically.
- **Online-edit safe:** tags are addressed by instance ID and checked against the controller's tag-table version,
  so an online edit never silently returns the wrong tag.
- **Thread-safe** drivers, released with `Dispose` (`using`).

## Install

```sh
dotnet add package Ciplink
```

Requires .NET 8 or later.

## Quick start

```csharp
using Ciplink;

using var plc = new LogixDriver("192.0.2.10");   // IP, IP/slot, or a full route such as 192.0.2.10/bp/2
plc.Open();

Tag counter = plc.Read("Counter");
Console.WriteLine(counter.IsOk ? $"{counter.Name} = {counter.Value}" : $"{counter.ErrorKind}: {counter.Error}");

foreach (Tag tag in plc.Read("Tank.Level", "Recipe{10}", "Motor.Running"))
    Console.WriteLine($"{tag.Name} ({tag.DataType}) = {tag.Value}");

plc.Write("Counter", 0);
plc.Write(("Tank.Setpoint", 75.5), ("Motor.Start", true));
```

Every read and write returns one `Tag` per request. A failure is reported on that tag through `Error` and
`ErrorKind` (NotFound, BadValue, Access and so on) instead of being thrown, so one bad tag never fails a whole
batch.

Values map to .NET types as `long` / `ulong` / `double` / `bool` / `string` for atomic types, `object?[]` for
arrays, and `Dictionary<string, object?>` for UDTs. S7 dates and times read as ISO 8601 strings; writes also take
`DateTime`, `DateTimeOffset`, `DateOnly`, `TimeOnly` and `TimeSpan`, and `BigInteger` for integers.

`ReadAsync` and `WriteAsync` are truly asynchronous: they queue the request and complete their task from the
driver, and reads queued together go out as one read. `Subscribe` polls tags and delivers the ones that changed
through an event or `await foreach`. A driver reconnects by itself after a lost link, and the `ConnectionChanged`
event tells you when it does.

```csharp
await plc.WriteAsync(("Setpoint", 75.5));
using Subscription sub = plc.Subscribe(new[] { "Counter" }, TimeSpan.FromMilliseconds(500));
await foreach (IReadOnlyList<Tag> changed in sub)
    Console.WriteLine(string.Join(", ", changed.Select(t => $"{t.Name} = {t.Value}")));
```

## More

- Documentation, with examples in C# and every other language: https://rowanrama.github.io/ciplink/
- Source and issues: https://github.com/RowanRama/ciplink
- License: MIT
