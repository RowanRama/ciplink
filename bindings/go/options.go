package ciplink

import (
	"encoding/json"
	"time"
)

// Forever, as SessionOptions.SocketTimeout, makes the socket block forever; as SessionOptions.KeepAlive, it never
// sends a keep-alive.
const Forever time.Duration = -1

// options is the JSON options object a constructor takes; only the keys set are sent, the rest keep the library's
// defaults.
type options map[string]any

func (o options) seconds(key string, d time.Duration) {
	switch {
	case d < 0:
		o[key] = nil
	case d > 0:
		o[key] = d.Seconds()
	}
}

func (o options) json() string {
	b, _ := json.Marshal(o) // only strings, numbers, bools and nil
	return string(b)
}

// SessionOptions are the connection settings every session driver (Logix, SLC, Modbus, S7comm-plus, classic S7,
// OPC UA) shares. The zero value keeps every default.
type SessionOptions struct {
	// SocketTimeout bounds each reply; 0 for the driver's default (5 s, Modbus 1 s, S7comm-plus 10 s), Forever to
	// wait forever. OPC UA uses OPCUAOptions.Timeout instead: NewOPCUA refuses this one (StatusInvalidArgument).
	SocketTimeout time.Duration
	// NoReconnect turns off reconnecting in the background after an open link is lost.
	NoReconnect bool
	// ReconnectMin is the wait before the first reconnect attempt, doubled after each failed one (default 100 ms).
	ReconnectMin time.Duration
	// ReconnectMax is the longest wait between reconnect attempts (default 10 s).
	ReconnectMax time.Duration
	// KeepAlive sends a small request after this long without traffic; 0 for the driver's default (30 s, S7comm-plus
	// 15 s, never on a Modbus serial port), Forever for never.
	KeepAlive time.Duration
	// MaxQueue is the most requests that may wait in the driver's queue: one more fails at once with a StatusComm
	// error "request queue full: N requests waiting". 0 for no limit (the default).
	MaxQueue int
	// RequestDeadline is the longest a request may wait in the queue: one taken later fails with a StatusComm error
	// without being sent. 0 for no limit (the default).
	RequestDeadline time.Duration
	// HexDump logs every request and reply frame as hex at LogDebug, target "ciplink::traffic" (see SetLogHandler).
	HexDump bool
}

func (s SessionOptions) add(o options) {
	o.seconds("socket_timeout", s.SocketTimeout)
	if s.NoReconnect {
		o["reconnect"] = false
	}
	o.seconds("reconnect_min", s.ReconnectMin)
	o.seconds("reconnect_max", s.ReconnectMax)
	o.seconds("keep_alive", s.KeepAlive)
	if s.MaxQueue > 0 {
		o["max_queue"] = s.MaxQueue
	}
	o.seconds("request_deadline", s.RequestDeadline)
	if s.HexDump {
		o["hex_dump"] = true
	}
}

// LogixOptions are the options of NewLogix.
type LogixOptions struct {
	SessionOptions
	// ConnectionSize is the Forward Open connection size in bytes, 1 to 65535 (0 for the default 4000).
	ConnectionSize int
	// NoInitTags skips uploading the tag list and data types on Open.
	NoInitTags bool
	// NoInitProgramTags skips the program-scoped tags.
	NoInitProgramTags bool
	// TagNamespaceFilter uploads only the tags whose name starts with it ("" for all).
	TagNamespaceFilter string
	// LazyTags looks each tag up on first use instead of uploading the whole list.
	LazyTags bool
	// TagCacheFile is a file to cache the uploaded tag list in ("" for none).
	TagCacheFile string
}

func (l LogixOptions) json() string {
	o := options{}
	l.SessionOptions.add(o)
	if l.ConnectionSize != 0 {
		o["connection_size"] = l.ConnectionSize
	}
	if l.NoInitTags {
		o["init_tags"] = false
	}
	if l.NoInitProgramTags {
		o["init_program_tags"] = false
	}
	if l.TagNamespaceFilter != "" {
		o["tag_namespace_filter"] = l.TagNamespaceFilter
	}
	if l.LazyTags {
		o["lazy_tags"] = true
	}
	if l.TagCacheFile != "" {
		o["tag_cache_file"] = l.TagCacheFile
	}
	return o.json()
}

// SLCOptions are the options of NewSLC.
type SLCOptions struct {
	SessionOptions
	// ConnectionSize is the connection size in bytes (0 for the default 500).
	ConnectionSize int
}

func (s SLCOptions) json() string {
	o := options{}
	s.SessionOptions.add(o)
	if s.ConnectionSize != 0 {
		o["connection_size"] = s.ConnectionSize
	}
	return o.json()
}

// CIPOptions are the options of NewCIP.
type CIPOptions struct {
	// SocketTimeout bounds each reply; 0 for the default 5 s, Forever to wait forever.
	SocketTimeout time.Duration
	// ConnectionSize is the connection size in bytes (0 for the default 4000).
	ConnectionSize int
}

func (c CIPOptions) json() string {
	o := options{}
	o.seconds("socket_timeout", c.SocketTimeout)
	if c.ConnectionSize != 0 {
		o["connection_size"] = c.ConnectionSize
	}
	return o.json()
}

// ModbusOptions are the options of NewModbus.
type ModbusOptions struct {
	SessionOptions
	// MapFile is the path of the map CSV that names the tags.
	MapFile string
	// MapCSV is the map CSV text itself (not with MapFile).
	MapCSV string
	// MaxRegisters is the most registers per read, 1 to 125 (0 for 125).
	MaxRegisters int
	// MaxBits is the most coils or discrete inputs per read, 1 to 2000 (0 for 2000).
	MaxBits int
	// MaxGap is the most unrequested registers or bits between two tags merged into one read (0 for the default 8;
	// a negative value for 0, no merging across gaps).
	MaxGap int
	// WordOrder of the tags without one: "ABCD" (default), "CDAB", "BADC" or "DCBA".
	WordOrder string
	// WriteMultiple always writes with FC15/16.
	WriteMultiple bool
	// KeepAliveAddress is a plain address the keep-alive reads instead of sending FC08.
	KeepAliveAddress string
}

func (m ModbusOptions) json() string {
	o := options{}
	m.SessionOptions.add(o)
	for k, v := range map[string]string{"map_file": m.MapFile, "map_csv": m.MapCSV, "word_order": m.WordOrder,
		"keep_alive_address": m.KeepAliveAddress} {
		if v != "" {
			o[k] = v
		}
	}
	if m.MaxRegisters != 0 {
		o["max_registers"] = m.MaxRegisters
	}
	if m.MaxBits != 0 {
		o["max_bits"] = m.MaxBits
	}
	switch {
	case m.MaxGap > 0:
		o["max_gap"] = m.MaxGap
	case m.MaxGap < 0:
		o["max_gap"] = 0
	}
	if m.WriteMultiple {
		o["write_multiple"] = true
	}
	return o.json()
}

// S7Options are the options of NewS7.
type S7Options struct {
	SessionOptions
	// Rack of the CPU (default 0).
	Rack int
	// Slot of the CPU; nil for the default 1 (an S7-300 is in slot 2): Slot: ciplink.Int(2), or ciplink.Int(0)
	// for slot 0.
	Slot *int
	// ConnectionType: 1 PG, 2 OP, 3 S7 basic; 0 for the default 1.
	ConnectionType int
	// LocalTSAP; nil for the default 0x0100.
	LocalTSAP *int
	// RemoteTSAP replaces the one made of connection type, rack and slot (0 for that one).
	RemoteTSAP int
	// PDUSize asked for in setup communication; 0 for the default 960.
	PDUSize int
	// MaxItems is the most items per request; 0 for the default 20.
	MaxItems int
}

func (s S7Options) json() string {
	o := options{}
	s.SessionOptions.add(o)
	for k, v := range map[string]int{"rack": s.Rack, "connection_type": s.ConnectionType,
		"remote_tsap": s.RemoteTSAP, "pdu_size": s.PDUSize, "max_items": s.MaxItems} {
		if v != 0 {
			o[k] = v
		}
	}
	if s.Slot != nil {
		o["slot"] = *s.Slot
	}
	if s.LocalTSAP != nil {
		o["local_tsap"] = *s.LocalTSAP
	}
	return o.json()
}

// Int is a pointer to v, for the optional numbers of S7Options.
func Int(v int) *int { return &v }

// S7PlusOptions are the options of NewS7Plus.
type S7PlusOptions struct {
	SessionOptions
	// NoInitTags skips browsing the symbol table on Open.
	NoInitTags bool
	// TLSFingerprint is the SHA-256 of the PLC certificate to require, hex with or without ':' ("" accepts any).
	TLSFingerprint string
}

func (s S7PlusOptions) json() string {
	o := options{}
	s.SessionOptions.add(o)
	if s.NoInitTags {
		o["init_tags"] = false
	}
	if s.TLSFingerprint != "" {
		o["tls_fingerprint"] = s.TLSFingerprint
	}
	return o.json()
}

// OPCUAOptions are the options of NewOPCUA.
type OPCUAOptions struct {
	SessionOptions
	// Timeout of each request; 0 for the default 10 s.
	Timeout time.Duration
	// SecurityPolicy: "None" (default), "Basic256Sha256", "Aes128_Sha256_RsaOaep" or "Aes256_Sha256_RsaPss".
	SecurityPolicy string
	// SecurityMode: "None" (default), "Sign" or "SignAndEncrypt".
	SecurityMode string
	// Username and Password make a username identity; anonymous without.
	Username, Password string
	// CertificatePath and PrivateKeyPath are the client certificate, absolute or relative to PKIDir, both or
	// neither (default a self-signed one made on first use).
	CertificatePath, PrivateKeyPath string
	// PKIDir is the certificate store (default per user).
	PKIDir string
	// TrustServerCerts, development only, accepts any server certificate unchecked. By default it must be in
	// PKIDir/trusted and valid; an unknown one is refused and kept in PKIDir/rejected, from where moving it to
	// trusted trusts it.
	TrustServerCerts bool
}

func (u OPCUAOptions) json() string {
	o := options{}
	u.SessionOptions.add(o)
	o.seconds("timeout", u.Timeout)
	for k, v := range map[string]string{"security_policy": u.SecurityPolicy, "security_mode": u.SecurityMode,
		"username": u.Username, "password": u.Password, "certificate_path": u.CertificatePath,
		"private_key_path": u.PrivateKeyPath, "pki_dir": u.PKIDir} {
		if v != "" {
			o[k] = v
		}
	}
	if u.TrustServerCerts {
		o["trust_server_certs"] = true
	}
	return o.json()
}

// SubscribeOptions are the options of Driver.Subscribe.
type SubscribeOptions struct {
	// Interval between reads of the tags; 0 for the default 1 s.
	Interval time.Duration
	// Deadband of numeric tags: a change smaller than this since the last value passed is not passed (0 for none).
	Deadband float64
}

func (s SubscribeOptions) json() string {
	o := options{}
	o.seconds("interval", s.Interval)
	if s.Deadband != 0 {
		o["deadband"] = s.Deadband
	}
	return o.json()
}
