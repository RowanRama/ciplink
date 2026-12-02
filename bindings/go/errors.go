package ciplink

import "fmt"

// Status is why a whole call failed: the CiplinkStatus of ciplink.h. Each status is also an error value to
// compare with errors.Is:
//
//	if errors.Is(err, ciplink.StatusComm) { ... }
type Status int

// The statuses of ciplink.h.
const (
	StatusOK              Status = 0 // success (never in an error)
	StatusComm            Status = 1 // connection or socket failure
	StatusData            Status = 2 // a value that cannot be encoded or a reply that cannot be decoded
	StatusResponse        Status = 3 // the device answered with an error
	StatusRequest         Status = 4 // the request could not be built from the input
	StatusInvalidArgument Status = 5 // a bad argument, such as malformed options
	StatusUnsupported     Status = 6 // this driver kind does not support the call
	StatusPanic           Status = 7 // a bug inside the native library; the driver stays usable
	StatusTimeout         Status = 8 // a wait timed out; the request carries on
	StatusCancelled       Status = 9 // the request was cancelled while queued and never sent
)

var statusNames = [...]string{"ok", "comm", "data", "response", "request", "invalid argument", "unsupported",
	"panic", "timeout", "cancelled"}

// String is the status name, such as "comm".
func (s Status) String() string {
	if s >= 0 && int(s) < len(statusNames) {
		return statusNames[s]
	}
	return fmt.Sprintf("status %d", int(s))
}

// Error makes a Status an error value, for errors.Is.
func (s Status) Error() string { return "ciplink: " + s.String() + " error" }

// Error is a failed call: its Status and the library's message. Per-tag failures of a read or write are not
// errors of the call; they are in each Tag's Error.
type Error struct {
	Status  Status
	Message string
	cause   error // the context error of a cancelled request
}

func newError(s Status, msg string) *Error {
	if msg == "" {
		msg = s.String() + " error"
	}
	return &Error{Status: s, Message: msg}
}

func (e *Error) Error() string { return e.Message }

// Is reports whether target is e's Status: errors.Is(err, ciplink.StatusComm).
func (e *Error) Is(target error) bool {
	s, ok := target.(Status)
	return ok && s == e.Status
}

// Unwrap is the context error (context.Canceled or context.DeadlineExceeded) of a request cancelled by its
// context, else nil.
func (e *Error) Unwrap() error { return e.cause }

// ErrorKind classifies a per-tag failure (TagError.Kind). Each kind is also an error value:
// errors.Is(tag.Err(), ciplink.KindNotFound).
type ErrorKind string

// The error kinds of a TagError.
const (
	KindNotFound     ErrorKind = "not_found"     // no such tag or address
	KindBadValue     ErrorKind = "bad_value"     // the value does not fit the tag
	KindBadRequest   ErrorKind = "bad_request"   // the tag name or request is malformed
	KindAccess       ErrorKind = "access"        // the tag is read-only or protected
	KindRefused      ErrorKind = "refused"       // the device refused the service
	KindTableChanged ErrorKind = "table_changed" // the controller's tag table changed
	KindComm         ErrorKind = "comm"          // a communication failure (see TagError.Comm)
	KindDevice       ErrorKind = "device"        // another device error status
	KindOther        ErrorKind = "other"         // anything else
)

func (k ErrorKind) Error() string { return "ciplink: " + string(k) }

// CommKind is the kind of a communication failure: TagError.Comm and ConnectionEvent.Comm. Each kind is also an
// error value: errors.Is(tag.Err(), ciplink.CommTimeout).
type CommKind string

// The communication failure kinds.
const (
	CommConnect      CommKind = "connect"       // the connection could not be made
	CommRefused      CommKind = "refused"       // the device refused the connection or session
	CommDNS          CommKind = "dns"           // the host name did not resolve
	CommTimeout      CommKind = "timeout"       // no reply in time
	CommLost         CommKind = "lost"          // an open link was lost
	CommNotConnected CommKind = "not_connected" // the driver is not open
	CommReconnecting CommKind = "reconnecting"  // the driver is reconnecting in the background
	CommClosed       CommKind = "closed"        // the driver was closed
	CommTLS          CommKind = "tls"           // the TLS handshake failed
	CommProtocol     CommKind = "protocol"      // the device broke the protocol
	CommQueueFull    CommKind = "queue_full"    // the request queue was full (SessionOptions.MaxQueue)
	CommDeadline     CommKind = "deadline"      // the request waited longer than SessionOptions.RequestDeadline
	CommCancelled    CommKind = "cancelled"     // the request was cancelled before it was sent
	CommInternal     CommKind = "internal"      // an internal failure
	CommOther        CommKind = "other"         // anything else
)

func (k CommKind) Error() string { return "ciplink: comm " + string(k) }

// TagError is the failure of one tag of a read or write.
type TagError struct {
	Message string
	Kind    ErrorKind
	// Status and Ext are the CIP general and extended status of the failure, nil when there is none.
	Status, Ext *int
	// Comm is the kind of a communication failure (Kind KindComm) when it is known, else "".
	Comm CommKind
}

func (e *TagError) Error() string { return e.Message }

// Is matches the error's Kind or Comm: errors.Is(err, ciplink.KindNotFound), errors.Is(err, ciplink.CommLost).
func (e *TagError) Is(target error) bool {
	switch t := target.(type) {
	case ErrorKind:
		return t == e.Kind
	case CommKind:
		return t != "" && t == e.Comm
	}
	return false
}
