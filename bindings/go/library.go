package ciplink

/*
#include "ciplink.h"
*/
import "C"

import "fmt"

// ABIVersion is the C ABI version this package was written for (CIPLINK_ABI_VERSION of its ciplink.h). The
// library's own version must match it; every constructor checks this before its first call.
const ABIVersion = C.CIPLINK_ABI_VERSION

// abiErr is the result of the ABI check, made once when the package loads.
var abiErr = abiMismatch(LibraryABIVersion(), ABIVersion)

// LibraryABIVersion is the C ABI version of the loaded native library.
func LibraryABIVersion() uint32 { return uint32(C.ciplink_abi_version()) }

// Version is the native library's version, such as "0.4.0".
func Version() string { return C.GoString(C.ciplink_version()) }

func abiMismatch(library uint32, expected uint32) error {
	if library != expected {
		return newError(StatusUnsupported, fmt.Sprintf("ciplink library ABI %d, Go package expects %d", library, expected))
	}
	return nil
}

// checkABI is the load-time ABI check's error, nil when the library matches.
func checkABI() error { return abiErr }
