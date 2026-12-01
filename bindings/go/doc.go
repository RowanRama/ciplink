// Package ciplink reads and writes PLC tags over EtherNet/IP (Allen-Bradley Logix, SLC 500 / MicroLogix, plain
// CIP), Modbus TCP and RTU, Siemens S7comm-plus (S7-1500 / S7-1200) and classic S7comm, and OPC UA, through
// cgo over the ciplink C library (crates/ciplink-ffi). All protocol logic is in the library; this package is a
// thin wrapper.
//
//	plc, err := ciplink.NewLogix("192.168.1.10/0", ciplink.LogixOptions{})
//	if err != nil { ... }
//	defer plc.Close()
//	if err := plc.Open(); err != nil { ... }
//	tags, err := plc.Read(ctx, "Counter", "Recipe.Speed")
//	for _, t := range tags {
//		if t.OK() { fmt.Println(t.Name, t.Value) } else { fmt.Println(t.Name, t.Err()) }
//	}
//
// # Drivers
//
// NewLogix, NewSLC, NewCIP, NewModbus, NewS7, NewS7Plus and NewOPCUA make a driver; each embeds *Driver (open,
// read, write, subscribe, connection events, stats) and adds its own calls. StartAdapter runs ciplink as an
// EtherNet/IP I/O device and StartTagServer the tag server.
//
// # Values
//
// A Tag's Value is nil, bool, int64 (uint64 above math.MaxInt64), float64, string, []byte, []any for arrays and
// Struct for structures (members in order). Write takes those and any Go integer, float, slice, array or map with
// string keys (see FormatValue).
//
// # Errors
//
// A call that fails as a whole returns an *Error with a Status (errors.Is(err, ciplink.StatusComm)). A tag that
// failed in a read or write is not an error of the call: its Tag.Error is a *TagError with an ErrorKind and, for
// communication failures, a CommKind (errors.Is(t.Err(), ciplink.KindNotFound)).
//
// # Threading
//
// Drivers are safe for concurrent use; concurrent reads are packed into one request by the driver's session
// thread. Read and Write queue the request and wait for it with context support: a cancelled context takes back a
// request still in the queue. Subscriptions and connection events arrive on channels fed by goroutines of the
// package that wait in C; no Go code runs on a library thread except the log handler's copy step (SetLogHandler),
// which uses a cgo.Handle and only copies the record into a channel.
//
// # Native library
//
// The package links the shared library built by `cargo build --release -p ciplink-ffi`: target/release of this
// repository by default, or the directory given with CGO_LDFLAGS="-L<dir>". At run time ciplink.dll must be on
// PATH (Windows); on Linux and macOS the default build records the library's directory as an rpath. The package
// checks the library's ABI version when it loads (ABIVersion); a mismatch makes every constructor fail with
// StatusUnsupported. See https://rowanrama.github.io/ciplink/go/.
package ciplink
