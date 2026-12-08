package ciplink

import (
	"encoding/json"
	"fmt"
	"strings"
)

// Tag is the result of one tag of a read or write (or of a generic message). A failed tag is not an error of the
// call: its Error is set and Value is nil.
type Tag struct {
	// Name is the tag as requested.
	Name string
	// Value is the value read (nil for a write or a failure), as ParseValue returns it.
	Value any
	// Type is the data type name, such as "DINT", "REAL[3]" or a structure's name; "" when unknown.
	Type string
	// Error is the failure, nil on success. Use Err for an error value.
	Error *TagError
}

// OK reports whether the tag succeeded.
func (t Tag) OK() bool { return t.Error == nil }

// Err is the tag's failure as an error, nil on success.
func (t Tag) Err() error {
	if t.Error == nil {
		return nil
	}
	return t.Error
}

func (t Tag) String() string {
	if t.Error != nil {
		return fmt.Sprintf("%s: error %s (%s)", t.Name, t.Error.Message, t.Error.Kind)
	}
	return fmt.Sprintf("%s = %v (%s)", t.Name, t.Value, t.Type)
}

type rawTag struct {
	Tag   string          `json:"tag"`
	Value json.RawMessage `json:"value"`
	Type  *string         `json:"type"`
	Error *struct {
		Message string    `json:"message"`
		Kind    ErrorKind `json:"kind"`
		Status  *int      `json:"status"`
		Ext     *int      `json:"ext"`
		Comm    *CommKind `json:"comm"`
	} `json:"error"`
}

func (r rawTag) tag() (Tag, error) {
	t := Tag{Name: r.Tag}
	if r.Type != nil {
		t.Type = *r.Type
	}
	if len(r.Value) > 0 {
		v, err := ParseValue(string(r.Value))
		if err != nil {
			return t, err
		}
		t.Value = v
	}
	if e := r.Error; e != nil {
		t.Error = &TagError{Message: e.Message, Kind: e.Kind, Status: e.Status, Ext: e.Ext}
		if e.Comm != nil {
			t.Error.Comm = *e.Comm
		}
	}
	return t, nil
}

// parseTags parses a result array.
func parseTags(text string) ([]Tag, error) {
	var raw []rawTag
	if err := json.Unmarshal([]byte(text), &raw); err != nil {
		return nil, fmt.Errorf("ciplink: bad result JSON: %w", err)
	}
	return rawTags(raw)
}

func rawTags(raw []rawTag) ([]Tag, error) {
	tags := make([]Tag, len(raw))
	for i, r := range raw {
		t, err := r.tag()
		if err != nil {
			return nil, err
		}
		tags[i] = t
	}
	return tags, nil
}

// parseTag parses one tag result.
func parseTag(text string) (Tag, error) {
	var r rawTag
	if err := json.Unmarshal([]byte(text), &r); err != nil {
		return Tag{}, fmt.Errorf("ciplink: bad result JSON: %w", err)
	}
	return r.tag()
}

// Object is a JSON object the library returns (controller info, identities, tag definitions, ...), with
// numbers as float64, as encoding/json decodes them. Their keys are listed in the wiki.
type Object = map[string]any

func parseJSON[T any](text string) (T, error) {
	var v T
	if err := json.Unmarshal([]byte(text), &v); err != nil {
		return v, fmt.Errorf("ciplink: bad JSON from the library: %w", err)
	}
	return v, nil
}

// parseIntegers is parseJSON with the integers as int64 (uint64 above math.MaxInt64) and only the other numbers as
// float64, as ParseValue does: a large integer, such as a 32-bit CRC, then stays an integer.
func parseIntegers[T any](text string) (T, error) {
	var v T
	d := json.NewDecoder(strings.NewReader(text))
	d.UseNumber()
	if err := d.Decode(&v); err != nil {
		return v, fmt.Errorf("ciplink: bad JSON from the library: %w", err)
	}
	var walk func(x any) any
	walk = func(x any) any {
		switch t := x.(type) {
		case json.Number:
			if n, err := parseNumber(string(t)); err == nil {
				return n
			}
		case map[string]any:
			for k, e := range t {
				t[k] = walk(e)
			}
		case []any:
			for i, e := range t {
				t[i] = walk(e)
			}
		case []Object:
			for _, e := range t {
				walk(e)
			}
		}
		return x
	}
	walk(v)
	return v, nil
}
