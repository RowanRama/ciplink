package ciplink

/*
#include <stdlib.h>
#include "ciplink.h"
*/
import "C"

import (
	"encoding/json"
	"sync"
	"time"
)

// TrendOptions are the options of LogixDriver.Trend.
type TrendOptions struct {
	// Period between samples; 0 for the default 10 ms (whole microseconds, at least 1 ms).
	Period time.Duration
	// Capacity is how many samples are kept until read, the oldest dropped when full (0 for 4096).
	Capacity int
	// Duration stops the trend by itself after this long (0 to run until closed).
	Duration time.Duration
}

func (t TrendOptions) json() string {
	o := options{}
	if t.Period > 0 {
		o["period_ms"] = float64(t.Period) / float64(time.Millisecond)
	}
	if t.Capacity > 0 {
		o["capacity"] = t.Capacity
	}
	o.seconds("duration", t.Duration)
	return o.json()
}

// TrendPen is a pen of a trend: its tag and the type sampled ("BOOL" for a bit).
type TrendPen struct {
	Tag  string `json:"tag"`
	Type string `json:"type"`
}

// TrendSample is one sample of every pen.
type TrendSample struct {
	// Time is the controller time of the sample.
	Time time.Time
	// Elapsed is the time since the trend started.
	Elapsed time.Duration
	// Values has one value per pen, in pen order (as ParseValue returns them).
	Values []any
}

// TrendInfo is a trend's state.
type TrendInfo struct {
	Pens      []TrendPen
	Period    time.Duration
	StartTime time.Time
	Running   bool  // until closed, its duration is over, or it failed
	Received  int64 // samples uploaded so far, dropped ones included
	Dropped   int64 // samples dropped because Capacity samples were waiting
	Error     string
}

// Trend is a running controller-side trend: the controller samples its pens every period into its trend buffer
// and a library thread uploads them on a connection of its own.
type Trend struct {
	mu sync.RWMutex
	h  *C.CiplinkTrend
}

// Trend starts a controller-side trend of tags (atomic tags, members or array elements of up to 32 bits, or bits
// such as "Tag.3") on a connection of its own. Anything else is a StatusRequest error.
func (d *LogixDriver) Trend(tags []string, opts TrendOptions) (*Trend, error) {
	arr, n, release := cStrings(tags)
	defer release()
	co := cString(opts.json())
	defer free(co)
	t := &Trend{}
	err := d.use(func(h *C.CiplinkDriver) error {
		return callThread(func() C.enum_CiplinkStatus { return C.ciplink_trend_start(h, arr, n, co, &t.h) })
	})
	if err != nil {
		return nil, err
	}
	return t, nil
}

var errTrendClosed = newError(StatusInvalidArgument, "ciplink: trend is closed")

func (t *Trend) jsonCall(f func(h *C.CiplinkTrend, out **C.char) C.enum_CiplinkStatus) (string, error) {
	t.mu.RLock()
	defer t.mu.RUnlock()
	if t.h == nil {
		return "", errTrendClosed
	}
	var text string
	err := callThread(func() C.enum_CiplinkStatus {
		var out *C.char
		st := f(t.h, &out)
		text = takeString(out)
		return st
	})
	return text, err
}

// Read takes the samples uploaded since the last Read, oldest first. Once the trend failed and every sample was
// taken, it returns the trend's error.
func (t *Trend) Read() ([]TrendSample, error) {
	text, err := t.jsonCall(func(h *C.CiplinkTrend, out **C.char) C.enum_CiplinkStatus { return C.ciplink_trend_read(h, out) })
	if err != nil {
		return nil, err
	}
	var raw []struct {
		TimestampUS int64             `json:"timestamp_us"`
		ElapsedUS   int64             `json:"elapsed_us"`
		Values      []json.RawMessage `json:"values"`
	}
	if err := json.Unmarshal([]byte(text), &raw); err != nil {
		return nil, err
	}
	samples := make([]TrendSample, len(raw))
	for i, r := range raw {
		values := make([]any, len(r.Values))
		for j, v := range r.Values {
			if values[j], err = ParseValue(string(v)); err != nil {
				return nil, err
			}
		}
		samples[i] = TrendSample{time.UnixMicro(r.TimestampUS).UTC(), time.Duration(r.ElapsedUS) * time.Microsecond, values}
	}
	return samples, nil
}

// Info is the trend's state.
func (t *Trend) Info() (TrendInfo, error) {
	text, err := t.jsonCall(func(h *C.CiplinkTrend, out **C.char) C.enum_CiplinkStatus { return C.ciplink_trend_info(h, out) })
	if err != nil {
		return TrendInfo{}, err
	}
	var raw struct {
		Pens        []TrendPen `json:"pens"`
		PeriodUS    int64      `json:"period_us"`
		StartTimeUS int64      `json:"start_time_us"`
		Running     bool       `json:"running"`
		Received    int64      `json:"received"`
		Dropped     int64      `json:"dropped"`
		Error       *string    `json:"error"`
	}
	if err := json.Unmarshal([]byte(text), &raw); err != nil {
		return TrendInfo{}, err
	}
	return TrendInfo{raw.Pens, time.Duration(raw.PeriodUS) * time.Microsecond, time.UnixMicro(raw.StartTimeUS).UTC(),
		raw.Running, raw.Received, raw.Dropped, deref(raw.Error)}, nil
}

// Stop stops the trend and waits for its cleanup; the samples uploaded until then can still be read. It returns
// the trend's error if it failed.
func (t *Trend) Stop() error {
	_, err := t.jsonCall(func(h *C.CiplinkTrend, _ **C.char) C.enum_CiplinkStatus { return C.ciplink_trend_close(h) })
	return err
}

// Close frees the trend; a running one is stopped without waiting. Calling it again does nothing.
func (t *Trend) Close() error {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.h != nil {
		C.ciplink_trend_free(t.h)
		t.h = nil
	}
	return nil
}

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
