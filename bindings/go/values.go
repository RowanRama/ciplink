package ciplink

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"math"
	"reflect"
	"sort"
	"strconv"
	"strings"
)

// Member is one member of a Struct.
type Member struct {
	Name  string
	Value any
}

// Struct is a structure value (a UDT, a TIMER, an S7 struct), its members in order.
type Struct []Member

// Get is the value of the member called name.
func (s Struct) Get(name string) (any, bool) {
	for _, m := range s {
		if m.Name == name {
			return m.Value, true
		}
	}
	return nil, false
}

// Map is the members by name (without their order).
func (s Struct) Map() map[string]any {
	m := make(map[string]any, len(s))
	for _, f := range s {
		m[f.Name] = f.Value
	}
	return m
}

// ParseValue parses the value JSON of the C ABI (docs/dev/json-shapes.md) into a Go value: nil, bool, int64
// (uint64 above math.MaxInt64), float64 (a number with '.' or an exponent, or {"$float": "NaN"}), string,
// []byte ({"$bytes": hex}), []any for arrays and Struct for structures.
func ParseValue(text string) (any, error) {
	d := json.NewDecoder(strings.NewReader(text))
	d.UseNumber()
	v, err := decodeValue(d)
	if err != nil {
		return nil, err
	}
	if _, err := d.Token(); err != io.EOF {
		return nil, fmt.Errorf("ciplink: trailing data after value JSON")
	}
	return v, nil
}

func decodeValue(d *json.Decoder) (any, error) {
	tok, err := d.Token()
	if err != nil {
		return nil, err
	}
	return decodeFrom(d, tok)
}

func decodeFrom(d *json.Decoder, tok json.Token) (any, error) {
	switch t := tok.(type) {
	case nil, bool, string:
		return t, nil
	case json.Number:
		return parseNumber(string(t))
	case json.Delim:
		if t == '[' {
			items := []any{}
			for d.More() {
				v, err := decodeValue(d)
				if err != nil {
					return nil, err
				}
				items = append(items, v)
			}
			_, err := d.Token() // ]
			return items, err
		}
		s := Struct{}
		for d.More() {
			key, err := d.Token()
			if err != nil {
				return nil, err
			}
			v, err := decodeValue(d)
			if err != nil {
				return nil, err
			}
			s = append(s, Member{Name: key.(string), Value: v})
		}
		if _, err := d.Token(); err != nil { // }
			return nil, err
		}
		if len(s) == 1 {
			if h, ok := s[0].Value.(string); ok {
				switch s[0].Name {
				case "$bytes":
					return hex.DecodeString(h)
				case "$float":
					switch h {
					case "NaN":
						return math.NaN(), nil
					case "Infinity":
						return math.Inf(1), nil
					case "-Infinity":
						return math.Inf(-1), nil
					}
					return nil, fmt.Errorf("ciplink: bad $float value %q", h)
				}
			}
		}
		return s, nil
	}
	return nil, fmt.Errorf("ciplink: unexpected JSON token %v", tok)
}

func parseNumber(n string) (any, error) {
	if !strings.ContainsAny(n, ".eE") {
		if i, err := strconv.ParseInt(n, 10, 64); err == nil {
			return i, nil
		}
		if u, err := strconv.ParseUint(n, 10, 64); err == nil {
			return u, nil
		}
	}
	return strconv.ParseFloat(n, 64)
}

// FormatValue serializes a Go value into the value JSON of the C ABI. It takes nil, bool, every integer type,
// float32 and float64 (always written with '.' or an exponent, so the library reads them as floats), string,
// []byte, Struct, maps with string keys (structures), and slices and arrays of any of these. Anything else is an error of status StatusInvalidArgument.
func FormatValue(v any) (string, error) {
	var b bytes.Buffer
	if err := encodeValue(&b, v); err != nil {
		return "", err
	}
	return b.String(), nil
}

func encodeValue(b *bytes.Buffer, v any) error {
	switch t := v.(type) {
	case nil:
		b.WriteString("null")
	case bool:
		b.WriteString(strconv.FormatBool(t))
	case int:
		b.WriteString(strconv.FormatInt(int64(t), 10))
	case int8:
		b.WriteString(strconv.FormatInt(int64(t), 10))
	case int16:
		b.WriteString(strconv.FormatInt(int64(t), 10))
	case int32:
		b.WriteString(strconv.FormatInt(int64(t), 10))
	case int64:
		b.WriteString(strconv.FormatInt(t, 10))
	case uint:
		b.WriteString(strconv.FormatUint(uint64(t), 10))
	case uint8:
		b.WriteString(strconv.FormatUint(uint64(t), 10))
	case uint16:
		b.WriteString(strconv.FormatUint(uint64(t), 10))
	case uint32:
		b.WriteString(strconv.FormatUint(uint64(t), 10))
	case uint64:
		b.WriteString(strconv.FormatUint(t, 10))
	case float32:
		writeFloat(b, float64(t), 32)
	case float64:
		writeFloat(b, t, 64)
	case string:
		s, _ := json.Marshal(t)
		b.Write(s)
	case []byte:
		b.WriteString(`{"$bytes":"`)
		b.WriteString(hex.EncodeToString(t))
		b.WriteString(`"}`)
	case Struct:
		b.WriteByte('{')
		for i, m := range t {
			if i > 0 {
				b.WriteByte(',')
			}
			k, _ := json.Marshal(m.Name)
			b.Write(k)
			b.WriteByte(':')
			if err := encodeValue(b, m.Value); err != nil {
				return err
			}
		}
		b.WriteByte('}')
	default:
		return encodeReflect(b, v)
	}
	return nil
}

func encodeReflect(b *bytes.Buffer, v any) error {
	r := reflect.ValueOf(v)
	switch r.Kind() {
	case reflect.Slice, reflect.Array:
		b.WriteByte('[')
		for i := 0; i < r.Len(); i++ {
			if i > 0 {
				b.WriteByte(',')
			}
			if err := encodeValue(b, r.Index(i).Interface()); err != nil {
				return err
			}
		}
		b.WriteByte(']')
		return nil
	case reflect.Map:
		if r.Type().Key().Kind() != reflect.String {
			break
		}
		keys := make([]string, 0, r.Len())
		for _, k := range r.MapKeys() {
			keys = append(keys, k.String())
		}
		sort.Strings(keys) // members are matched by name; a fixed order keeps the JSON stable
		s := make(Struct, len(keys))
		for i, k := range keys {
			s[i] = Member{Name: k, Value: r.MapIndex(reflect.ValueOf(k).Convert(r.Type().Key())).Interface()}
		}
		return encodeValue(b, s)
	case reflect.Bool, reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64, reflect.Uint,
		reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64, reflect.Float32, reflect.Float64,
		reflect.String:
		// a named type over a basic one
		return encodeValue(b, r.Convert(basicType(r.Kind())).Interface())
	case reflect.Pointer, reflect.Interface:
		if r.IsNil() {
			b.WriteString("null")
			return nil
		}
		return encodeValue(b, r.Elem().Interface())
	}
	return newError(StatusInvalidArgument, fmt.Sprintf("ciplink: cannot write a %T value", v))
}

func basicType(k reflect.Kind) reflect.Type {
	switch k {
	case reflect.Bool:
		return reflect.TypeOf(false)
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
		return reflect.TypeOf(int64(0))
	case reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64:
		return reflect.TypeOf(uint64(0))
	case reflect.Float32, reflect.Float64:
		return reflect.TypeOf(float64(0))
	}
	return reflect.TypeOf("")
}

func writeFloat(b *bytes.Buffer, f float64, bits int) {
	switch {
	case math.IsNaN(f):
		b.WriteString(`{"$float":"NaN"}`)
	case math.IsInf(f, 1):
		b.WriteString(`{"$float":"Infinity"}`)
	case math.IsInf(f, -1):
		b.WriteString(`{"$float":"-Infinity"}`)
	default:
		s := strconv.FormatFloat(f, 'g', -1, bits)
		if !strings.ContainsAny(s, ".eE") {
			s += ".0"
		}
		b.WriteString(s)
	}
}
