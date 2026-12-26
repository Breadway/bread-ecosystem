package main

// Minimal IPP/1.1 (RFC 8011) client for CUPS.
//
// It speaks the protocol directly over the CUPS domain socket
// (or an IPP host given in CUPS_SERVER), so nothing is scraped from
// lpstat output and no external IPP library is needed.

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"strconv"
	"strings"
	"time"
)

// IPP operations used by this server.
const (
	opPrintJob             = 0x0002
	opValidateJob          = 0x0004
	opCancelJob            = 0x0008
	opGetJobAttributes     = 0x0009
	opGetJobs              = 0x000A
	opGetPrinterAttributes = 0x000B
	opPausePrinter         = 0x0010
	opResumePrinter        = 0x0011
	opCUPSGetDefault       = 0x4001
	opCUPSGetPrinters      = 0x4002
	opCUPSAcceptJobs       = 0x4008
	opCUPSRejectJobs       = 0x4009
)

// Delimiter tags.
const (
	tagOperation     = 0x01
	tagJob           = 0x02
	tagEndOfAttrs    = 0x03
	tagPrinter       = 0x04
	tagUnsupported   = 0x05
	tagSubscription  = 0x06
	tagEventNotif    = 0x07
	tagResource      = 0x08
	tagDocument      = 0x09
	tagSystem        = 0x0A
	tagBegCollection = 0x34
	tagEndCollection = 0x37
)

// Value tags (the subset we write or read).
const (
	tagInteger         = 0x21
	tagBoolean         = 0x22
	tagEnum            = 0x23
	tagOctetString     = 0x30
	tagDateTime        = 0x31
	tagResolution      = 0x32
	tagRangeOfInteger  = 0x33
	tagTextWithLang    = 0x35
	tagNameWithLang    = 0x36
	tagTextWithoutLang = 0x41
	tagNameWithoutLang = 0x42
	tagKeyword         = 0x44
	tagURI             = 0x45
	tagURIScheme       = 0x46
	tagCharset         = 0x47
	tagNaturalLanguage = 0x48
	tagMIMEType        = 0x49
	tagMemberAttrName  = 0x4A
)

// Attr is one IPP attribute, possibly holding several values.
type Attr struct {
	Tag     byte
	Name    string
	Values  [][]byte
	Members []Attr // populated for collection values
}

// First returns the first value of the attribute.
func (a Attr) First() []byte {
	if len(a.Values) == 0 {
		return nil
	}
	return a.Values[0]
}

// Text renders the first value as a string.
func (a Attr) Text() string {
	return string(a.First())
}

// Int renders the first value as an integer (0 when absent/invalid).
func (a Attr) Int() int64 {
	v := a.First()
	if len(v) != 4 {
		return 0
	}
	return int64(int32(binary.BigEndian.Uint32(v)))
}

// Bool renders the first value as a boolean.
func (a Attr) Bool() bool {
	v := a.First()
	return len(v) == 1 && v[0] != 0
}

// Strings renders every value as a string.
func (a Attr) Strings() []string {
	out := make([]string, 0, len(a.Values))
	for _, v := range a.Values {
		out = append(out, string(v))
	}
	return out
}

// Ints renders every value as an integer.
func (a Attr) Ints() []int64 {
	out := make([]int64, 0, len(a.Values))
	for _, v := range a.Values {
		if len(v) == 4 {
			out = append(out, int64(int32(binary.BigEndian.Uint32(v))))
		}
	}
	return out
}

// Group is one attribute group of a message.
type Group struct {
	Tag   byte
	Attrs []Attr
}

// Message is a parsed IPP request or response.
type Message struct {
	Status uint16 // status code in responses
	Op     uint16 // operation id in requests
	ReqID  uint32
	Groups []Group
	Data   []byte // document data (requests only, unused when parsing responses)
}

// Find returns the first attribute with the given name, searching the
// groups whose tags are in want (all groups when want is empty).
func (m *Message) Find(name string, want ...byte) (Attr, bool) {
	for _, g := range m.Groups {
		if len(want) > 0 && !containsTag(want, g.Tag) {
			continue
		}
		for _, a := range g.Attrs {
			if strings.EqualFold(a.Name, name) {
				return a, true
			}
		}
	}
	return Attr{}, false
}

// GroupAttrs returns the attributes of every group with the given tag.
func (m *Message) GroupAttrs(tag byte) [][]Attr {
	var out [][]Attr
	for _, g := range m.Groups {
		if g.Tag == tag {
			out = append(out, g.Attrs)
		}
	}
	return out
}

func containsTag(tags []byte, t byte) bool {
	for _, x := range tags {
		if x == t {
			return true
		}
	}
	return false
}

// ---------------------------------------------------------------- encoding

type writer struct {
	buf bytes.Buffer
}

func newRequest(op uint16, charset string) (*writer, error) {
	w := &writer{}
	w.buf.Write([]byte{0x02, 0x00}) // IPP/2.0
	w.writeUint16(op)
	w.writeUint32(1) // request-id
	w.buf.WriteByte(tagOperation)
	w.attr(tagCharset, "attributes-charset", []byte(charset))
	w.attr(tagNaturalLanguage, "attributes-natural-language", []byte("en"))
	return w, nil
}

func (w *writer) writeUint16(v uint16) {
	var b [2]byte
	binary.BigEndian.PutUint16(b[:], v)
	w.buf.Write(b[:])
}

func (w *writer) writeUint32(v uint32) {
	var b [4]byte
	binary.BigEndian.PutUint32(b[:], v)
	w.buf.Write(b[:])
}

func (w *writer) group(tag byte) {
	w.buf.WriteByte(tag)
}

// attr appends an attribute with a name and one value.
func (w *writer) attr(tag byte, name string, value []byte) {
	w.buf.WriteByte(tag)
	w.writeUint16(uint16(len(name)))
	w.buf.WriteString(name)
	w.writeUint16(uint16(len(value)))
	w.buf.Write(value)
}

// multi appends an attribute with several values sharing one tag.
func (w *writer) multi(tag byte, name string, values []string) {
	if len(values) == 0 {
		return
	}
	w.attr(tag, name, []byte(values[0]))
	for _, v := range values[1:] {
		w.buf.WriteByte(tag)
		w.writeUint16(0)
		w.writeUint16(uint16(len(v)))
		w.buf.WriteString(v)
	}
}

func (w *writer) integer(name string, v int32) {
	var b [4]byte
	binary.BigEndian.PutUint32(b[:], uint32(v))
	w.attr(tagInteger, name, b[:])
}

func (w *writer) boolean(name string, v bool) {
	if v {
		w.attr(tagBoolean, name, []byte{1})
	} else {
		w.attr(tagBoolean, name, []byte{0})
	}
}

func (w *writer) finish() []byte {
	w.buf.WriteByte(tagEndOfAttrs)
	return w.buf.Bytes()
}

// ---------------------------------------------------------------- decoding

func parseMessage(b []byte) (*Message, error) {
	if len(b) < 8 {
		return nil, fmt.Errorf("short IPP response (%d bytes)", len(b))
	}
	m := &Message{
		Status: binary.BigEndian.Uint16(b[2:4]),
		ReqID:  binary.BigEndian.Uint32(b[4:8]),
	}
	pos := 8
	cur := -1
	for pos < len(b) {
		tag := b[pos]
		if tag == tagEndOfAttrs {
			break
		}
		if tag < 0x10 { // delimiter
			m.Groups = append(m.Groups, Group{Tag: tag})
			cur = len(m.Groups) - 1
			pos++
			continue
		}
		a, n, err := readAttr(b[pos:])
		if err != nil {
			return nil, err
		}
		if cur < 0 {
			m.Groups = append(m.Groups, Group{Tag: tagOperation})
			cur = 0
		}
		attrs := m.Groups[cur].Attrs
		if a.Name == "" && len(attrs) > 0 && attrs[len(attrs)-1].Tag == a.Tag {
			// Additional value for the preceding attribute (name-length 0).
			attrs[len(attrs)-1].Values = append(attrs[len(attrs)-1].Values, a.Values...)
			m.Groups[cur].Attrs = attrs
		} else {
			m.Groups[cur].Attrs = append(attrs, a)
		}
		pos += n
	}
	return m, nil
}

func readAttr(b []byte) (Attr, int, error) {
	if len(b) < 3 {
		return Attr{}, 0, errors.New("truncated IPP attribute")
	}
	tag := b[0]
	nameLen := int(binary.BigEndian.Uint16(b[1:3]))
	pos := 3
	if len(b) < pos+nameLen+2 {
		return Attr{}, 0, errors.New("truncated IPP attribute name")
	}
	name := string(b[pos : pos+nameLen])
	pos += nameLen
	valLen := int(binary.BigEndian.Uint16(b[pos : pos+2]))
	pos += 2
	if len(b) < pos+valLen {
		return Attr{}, 0, errors.New("truncated IPP attribute value")
	}
	a := Attr{Tag: tag, Name: name, Values: [][]byte{b[pos : pos+valLen]}}
	pos += valLen

	if tag == tagBegCollection {
		for {
			if pos >= len(b) {
				return Attr{}, 0, errors.New("unterminated IPP collection")
			}
			if b[pos] == tagEndCollection {
				pos += 1 + 2 + 2 // tag, empty name, empty value
				break
			}
			m, n, err := readAttr(b[pos:])
			if err != nil {
				return Attr{}, 0, err
			}
			a.Members = append(a.Members, m)
			pos += n
		}
	}
	return a, pos, nil
}

// valueText renders an attribute value for humans / JSON.
func valueText(a Attr) any {
	vals := a.Values
	if len(vals) == 0 {
		return ""
	}
	render := func(v []byte) any {
		switch a.Tag {
		case tagInteger:
			if len(v) == 4 {
				return int64(int32(binary.BigEndian.Uint32(v)))
			}
		case tagEnum:
			if len(v) == 4 {
				return int64(int32(binary.BigEndian.Uint32(v)))
			}
		case tagBoolean:
			return len(v) == 1 && v[0] != 0
		case tagRangeOfInteger:
			if len(v) == 8 {
				return fmt.Sprintf("%d-%d",
					int32(binary.BigEndian.Uint32(v[0:4])),
					int32(binary.BigEndian.Uint32(v[4:8])))
			}
		case tagResolution:
			if len(v) == 9 {
				x := binary.BigEndian.Uint32(v[0:4])
				y := binary.BigEndian.Uint32(v[4:8])
				unit := "dpi"
				if v[8] == 4 {
					unit = "dpcm"
				}
				return fmt.Sprintf("%dx%d%s", x, y, unit)
			}
		case tagDateTime:
			if len(v) == 11 {
				return formatDateTime(v)
			}
		case tagTextWithLang, tagNameWithLang:
			if len(v) >= 4 {
				ll := int(binary.BigEndian.Uint16(v[0:2]))
				if len(v) >= 4+ll {
					tl := int(binary.BigEndian.Uint16(v[2+ll : 4+ll]))
					if len(v) >= 4+ll+tl {
						return string(v[4+ll : 4+ll+tl])
					}
				}
			}
		}
		return string(v)
	}
	if len(vals) == 1 {
		return render(vals[0])
	}
	out := make([]any, 0, len(vals))
	for _, v := range vals {
		out = append(out, render(v))
	}
	return out
}

func formatDateTime(v []byte) string {
	year := int(binary.BigEndian.Uint16(v[0:2]))
	month, day := int(v[2]), int(v[3])
	hour, min, sec, dsec := int(v[4]), int(v[5]), int(v[6]), int(v[7])
	sign := "+"
	offH, offM := 0, 0
	if v[8] == '-' {
		sign = "-"
	}
	if len(v) >= 11 {
		offH, offM = int(v[9]), int(v[10])
	}
	return fmt.Sprintf("%04d-%02d-%02dT%02d:%02d:%02d.%d%s%02d:%02d",
		year, month, day, hour, min, sec, dsec, sign, offH, offM)
}

// ---------------------------------------------------------------- transport

// Client talks IPP to the CUPS scheduler.
type Client struct {
	http    *http.Client
	baseURL string
	target  string // human-readable description for errors
	timeout time.Duration
}

// NewClient builds a client for the local CUPS scheduler.
//
// CUPS_SERVER is honoured: a path such as /run/cups/cups.sock uses the
// domain socket, anything else is treated as an IPP host ("host" or
// "host:port", optionally with a scheme).
func NewClient() *Client {
	timeout := 8 * time.Second
	if s := os.Getenv("CUPS_MCP_TIMEOUT"); s != "" {
		if d, err := time.ParseDuration(s); err == nil && d > 0 {
			timeout = d
		} else if n, err := strconv.Atoi(s); err == nil && n > 0 {
			timeout = time.Duration(n) * time.Second
		}
	}

	c := &Client{
		timeout: timeout,
		http: &http.Client{
			Timeout: timeout,
			CheckRedirect: func(*http.Request, []*http.Request) error {
				return http.ErrUseLastResponse
			},
		},
		baseURL: "http://localhost/",
		target:  "cups socket /run/cups/cups.sock",
	}

	socket := ""
	server := os.Getenv("CUPS_SERVER")
	if server == "" {
		server = "/run/cups/cups.sock"
		if _, err := os.Stat(server); err != nil {
			// Fall back to TCP loopback when there is no domain socket.
			c.baseURL = "http://localhost:631/"
			c.target = "http://localhost:631"
			return c
		}
	}
	if strings.HasPrefix(server, "/") {
		socket = server
		c.target = "cups socket " + socket
	} else {
		if !strings.Contains(server, "://") {
			server = "http://" + server
		}
		server = strings.TrimSuffix(server, "/")
		c.baseURL = server + "/"
		c.target = server
	}

	if socket != "" {
		dialer := &net.Dialer{Timeout: timeout}
		c.http.Transport = &http.Transport{
			DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
				return dialer.DialContext(ctx, "unix", socket)
			},
			MaxIdleConns:    2,
			IdleConnTimeout: 30 * time.Second,
			// The CUPS socket serves plain HTTP over a unix socket.
			DisableKeepAlives: true,
		}
	}
	return c
}

// do sends an IPP request and parses the response.
func (c *Client) do(op uint16, build func(*writer), body io.Reader, bodyLen int64) (*Message, error) {
	w, err := newRequest(op, "utf-8")
	if err != nil {
		return nil, err
	}
	build(w)
	header := w.finish()

	bodyReader := io.Reader(bytes.NewReader(header))
	contentLen := int64(len(header))
	if body != nil {
		bodyReader = io.MultiReader(bytes.NewReader(header), body)
		if bodyLen >= 0 {
			contentLen = int64(len(header)) + bodyLen
		} else {
			contentLen = -1
		}
	}

	req, err := http.NewRequest(http.MethodPost, c.baseURL, bodyReader)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", "application/ipp")
	req.ContentLength = contentLen

	resp, err := c.http.Do(req)
	if err != nil {
		if errors.Is(err, context.DeadlineExceeded) || os.IsTimeout(err) {
			return nil, fmt.Errorf("CUPS did not answer within %s (%s) - is cupsd running?", c.timeout, c.target)
		}
		var netErr net.Error
		if errors.As(err, &netErr) && netErr.Timeout() {
			return nil, fmt.Errorf("CUPS did not answer within %s (%s) - is cupsd running?", c.timeout, c.target)
		}
		return nil, fmt.Errorf("cannot reach CUPS at %s: %v", c.target, err)
	}
	defer resp.Body.Close()

	data, err := io.ReadAll(io.LimitReader(resp.Body, 8<<20))
	if err != nil {
		return nil, fmt.Errorf("reading CUPS response: %v", err)
	}
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("CUPS returned HTTP %d for the IPP request (%s)", resp.StatusCode, strings.TrimSpace(string(data)))
	}
	m, err := parseMessage(data)
	if err != nil {
		return nil, fmt.Errorf("bad IPP response from CUPS: %v", err)
	}
	if m.Status >= 0x0400 {
		reason := statusName(m.Status)
		if msg, ok := m.Find("status-message"); ok && msg.Text() != "" {
			reason = fmt.Sprintf("%s (%s)", reason, msg.Text())
		}
		return m, &IPPError{Status: m.Status, Reason: reason}
	}
	return m, nil
}

// IPPError is a non-successful IPP status returned by CUPS.
type IPPError struct {
	Status uint16
	Reason string
}

func (e *IPPError) Error() string { return e.Reason }

// IsNotFound reports whether the IPP error means "no such object".
func IsNotFound(err error) bool {
	var ie *IPPError
	return errors.As(err, &ie) && ie.Status == 0x0406
}

func statusName(code uint16) string {
	switch code {
	case 0x0400:
		return "bad request"
	case 0x0401:
		return "forbidden"
	case 0x0402:
		return "not authenticated"
	case 0x0403:
		return "not authorized"
	case 0x0404:
		return "not possible"
	case 0x0405:
		return "timeout"
	case 0x0406:
		return "not found"
	case 0x0407:
		return "gone"
	case 0x0408:
		return "request entity too large"
	case 0x0409:
		return "request value too long"
	case 0x040A:
		return "document format not supported"
	case 0x040B:
		return "attributes or values not supported"
	case 0x040C:
		return "URI scheme not supported"
	case 0x040D:
		return "charset not supported"
	case 0x040E:
		return "conflicting attributes"
	case 0x0500:
		return "internal error"
	case 0x0501:
		return "operation not supported"
	case 0x0502:
		return "service unavailable"
	case 0x0503:
		return "version not supported"
	case 0x0504:
		return "device error"
	case 0x0505:
		return "temporary error"
	case 0x0506:
		return "not accepting jobs"
	case 0x0507:
		return "busy"
	case 0x0508:
		return "job canceled"
	}
	return fmt.Sprintf("IPP status 0x%04x", code)
}
