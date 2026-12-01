package ciplink

/*
#include "shim.h"
*/
import "C"

import (
	"runtime/cgo"
	"strconv"
	"sync"
)

// LogLevel is a level of the library's log, from least to most verbose (CiplinkLogLevel in ciplink.h).
type LogLevel int

// The log levels.
const (
	LogOff   LogLevel = 0 // nothing
	LogError LogLevel = 1 // failures
	LogWarn  LogLevel = 2 // something went wrong and was handled: a lost link, a failed reconnect, a full queue
	LogInfo  LogLevel = 3 // connections opened and closed, connection state changes
	LogDebug LogLevel = 4 // each request; with SessionOptions.HexDump every frame as hex (target "ciplink::traffic")
	LogTrace LogLevel = 5 // the most verbose: every packet
)

func (l LogLevel) String() string {
	switch l {
	case LogOff:
		return "off"
	case LogError:
		return "error"
	case LogWarn:
		return "warn"
	case LogInfo:
		return "info"
	case LogDebug:
		return "debug"
	case LogTrace:
		return "trace"
	}
	return "level " + strconv.Itoa(int(l))
}

// LogRecord is one record of the library's log.
type LogRecord struct {
	Level LogLevel
	// Target is the Rust module that logged it, such as "ciplink::session", or "ciplink::traffic" for the hex dump.
	Target  string
	Message string
}

// logBuffer is how many records may wait for the handler; more are dropped rather than holding up the library.
const logBuffer = 4096

type logSink struct {
	records chan LogRecord
	done    chan struct{} // closed once the handler had its last record
}

var (
	logMu      sync.Mutex
	logCurrent *logSink
	logHandle  cgo.Handle
)

// SetLogHandler passes the library's log records at level or more severe to handler, for the whole process and
// every driver; a nil handler (or LogOff) turns logging off. The library calls back on its own threads; the
// binding copies each record into a buffered channel and calls handler on one goroutine of its own, in order, so
// handler may call the library (but not SetLogHandler, which waits for it). When handler falls behind by more than
// 4096 records, the newer ones are dropped. Once SetLogHandler returns the old handler has had its last record.
//
// It fails with StatusUnsupported when another Rust logger runs in the process, and StatusInvalidArgument for a
// level outside LogOff to LogTrace.
func SetLogHandler(level LogLevel, handler func(LogRecord)) error {
	if err := checkABI(); err != nil {
		return err
	}
	logMu.Lock()
	defer logMu.Unlock()
	var sink *logSink
	var h cgo.Handle
	if handler != nil && level != LogOff {
		sink = &logSink{records: make(chan LogRecord, logBuffer), done: make(chan struct{})}
		h = cgo.NewHandle(sink)
	}
	if err := callThread(func() C.enum_CiplinkStatus { return C.cl_set_log(C.uintptr_t(h), C.int32_t(level)) }); err != nil {
		if h != 0 {
			h.Delete()
		}
		return err
	}
	// the old callback is not running and will not run again: its handle and channel can go
	if logCurrent != nil {
		logHandle.Delete()
		close(logCurrent.records)
		<-logCurrent.done
	}
	logCurrent, logHandle = sink, h
	if sink != nil {
		go func() {
			defer close(sink.done)
			for r := range sink.records {
				handler(r)
			}
		}()
	}
	return nil
}

//export goCiplinkLog
func goCiplinkLog(user C.uintptr_t, level C.int, target, message *C.char) {
	sink := cgo.Handle(user).Value().(*logSink)
	select {
	case sink.records <- LogRecord{Level: LogLevel(level), Target: C.GoString(target), Message: C.GoString(message)}:
	default: // the handler is behind: drop rather than block a library thread
	}
}
