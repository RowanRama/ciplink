package ciplink

/*
#include "ciplink.h"
*/
import "C"

import "sync"

// TagServer is the tag server (the ciplink-server crate) running in this process on threads of its own.
type TagServer struct {
	mu sync.Mutex
	h  *C.CiplinkServer
	// Address is the address the server listens on, such as "127.0.0.1:8765".
	Address string
}

// TagServerOptions are the options of StartTagServer.
type TagServerOptions struct {
	// Mock serves simulated values from each PLC's mock_tags file.
	Mock bool
	// Host and Port override the config's ("" and 0 keep it; AnyPort picks a free port).
	Host string
	Port int
}

// StartTagServer starts the tag server of a config file (the TOML file of `ciplink-server run --config`) and
// returns once it listens. A config that cannot be read or is wrong is a StatusInvalidArgument error; a port that
// is taken a StatusComm error.
func StartTagServer(configPath string, opts TagServerOptions) (*TagServer, error) {
	if err := checkABI(); err != nil {
		return nil, err
	}
	o := options{}
	if opts.Mock {
		o["mock"] = true
	}
	if opts.Host != "" {
		o["host"] = opts.Host
	}
	switch {
	case opts.Port < 0:
		o["port"] = 0
	case opts.Port > 0:
		o["port"] = opts.Port
	}
	cp, co := cString(configPath), cString(o.json())
	defer free(cp)
	defer free(co)
	s := &TagServer{}
	if err := callThread(func() C.enum_CiplinkStatus { return C.ciplink_server_start(cp, co, &s.h) }); err != nil {
		return nil, err
	}
	var out *C.char
	if err := callThread(func() C.enum_CiplinkStatus { return C.ciplink_server_address(s.h, &out) }); err != nil {
		_ = s.Close()
		return nil, err
	}
	s.Address = takeString(out)
	return s, nil
}

// Close stops the server and frees it: pressed momentary buttons are released, the PLC connections closed and the
// audit log flushed before it returns. Calling it again does nothing.
func (s *TagServer) Close() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.h == nil {
		return nil
	}
	h := s.h
	s.h = nil
	return callThread(func() C.enum_CiplinkStatus { return C.ciplink_server_stop(h) })
}
