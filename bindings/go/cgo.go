package ciplink

// The native library is crates/ciplink-ffi, built with `cargo build --release -p ciplink-ffi`. By default the
// package links the build in this repository's target/release; a module used from elsewhere (the Go module
// cache) adds its own directory with CGO_LDFLAGS="-L/path/to/lib" (see docs/go.md). On Windows the DLL is named
// with -l: so MinGW links ciplink.dll itself and never the MSVC static library ciplink.lib next to it.

/*
#cgo CFLAGS: -I${SRCDIR}/include
#cgo LDFLAGS: -L${SRCDIR}/../../target/release
#cgo windows LDFLAGS: -l:ciplink.dll
#cgo linux LDFLAGS: -lciplink -Wl,-rpath,${SRCDIR}/../../target/release
#cgo darwin LDFLAGS: -lciplink -Wl,-rpath,${SRCDIR}/../../target/release
#include <stdlib.h>
#include "ciplink.h"
*/
import "C"

import (
	"runtime"
	"unsafe"
)

// cString is a C copy of s; free it with C.free.
func cString(s string) *C.char { return C.CString(s) }

// optString is NULL for "", else a C copy of s.
func optString(s string) *C.char {
	if s == "" {
		return nil
	}
	return C.CString(s)
}

func free(p *C.char) {
	if p != nil {
		C.free(unsafe.Pointer(p))
	}
}

// cStrings is a C array of C copies of ss (nil when empty); free it with its release function.
func cStrings(ss []string) (**C.char, C.size_t, func()) {
	if len(ss) == 0 {
		return nil, 0, func() {}
	}
	arr := make([]*C.char, len(ss))
	for i, s := range ss {
		arr[i] = C.CString(s)
	}
	release := func() {
		for _, p := range arr {
			C.free(unsafe.Pointer(p))
		}
	}
	// the slice holds only C pointers, so passing its Go memory to C is allowed
	return (**C.char)(unsafe.Pointer(&arr[0])), C.size_t(len(ss)), release
}

// takeString copies a library string and frees it.
func takeString(p *C.char) string {
	if p == nil {
		return ""
	}
	s := C.GoString(p)
	C.ciplink_string_free(p)
	return s
}

// takeBytes copies a library byte buffer and frees it.
func takeBytes(p *C.uint8_t, n C.size_t) []byte {
	if p == nil {
		return []byte{}
	}
	b := C.GoBytes(unsafe.Pointer(p), C.int(n))
	C.ciplink_bytes_free(p, n)
	return b
}

// cBytes is a C copy of b (NULL when empty); free it with C.free.
func cBytes(b []byte) (*C.uint8_t, C.size_t) {
	if len(b) == 0 {
		return nil, 0
	}
	return (*C.uint8_t)(C.CBytes(b)), C.size_t(len(b))
}

// cBytesNonNil is a C copy of b that is not NULL even when b is empty; free it with C.free.
func cBytesNonNil(b []byte) *C.uint8_t {
	p := (*C.uint8_t)(C.malloc(C.size_t(len(b) + 1)))
	if len(b) > 0 {
		copy(unsafe.Slice((*byte)(unsafe.Pointer(p)), len(b)), b)
	}
	return p
}

// callThread runs f, a call that reports a failure through the calling thread's last error, and turns a failed
// status into an *Error. The goroutine stays on one OS thread so the message read is the one f left.
func callThread(f func() C.enum_CiplinkStatus) error {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	st := f()
	if st == C.CIPLINK_STATUS_OK {
		return nil
	}
	return newError(Status(st), takeString(C.ciplink_last_error(nil)))
}
