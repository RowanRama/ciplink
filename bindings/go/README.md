# ciplink for Go

`github.com/RowanRama/ciplink/bindings/go` (package `ciplink`) reads and writes PLC tags over EtherNet/IP (Logix,
SLC 500 / MicroLogix, plain CIP), Modbus TCP and RTU, Siemens S7comm-plus and classic S7comm, and OPC UA, through cgo
over the ciplink C library. All protocol logic is in the Rust core; this package is a thin wrapper.

```sh
go get github.com/RowanRama/ciplink/bindings/go
export CGO_LDFLAGS="-L/path/to/ciplink/lib -Wl,-rpath,/path/to/ciplink/lib"   # the ciplink-ffi archive of the same release
```

In this repository: `cargo build --release -p ciplink-ffi`, then `go test ./...` here (on Windows with
`target/release` on `PATH`). The tests run against `ciplink-sim`, never a real device.

Guide: [Go](https://rowanrama.github.io/ciplink/go/) in the ciplink wiki. API: `go doc github.com/RowanRama/ciplink/bindings/go`.
