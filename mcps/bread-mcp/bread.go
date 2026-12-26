// bread.go: a small client for breadd's Unix-socket IPC.
//
// Wire format (bread Documentation.md, "Dictionary: IPC protocol"):
//
//	newline-delimited JSON on $XDG_RUNTIME_DIR/bread/breadd.sock
//	request : {"id":"1","method":"state.get","params":{"key":"monitors"}}
//	response: {"id":"1","result":{...}}  or  {"id":"1","error":"..."}
//
// Socket resolution mirrors bread_shared::resolve_socket_path():
//
//	$BREAD_SOCKET_PATH, then [daemon].socket_path in ~/.config/bread/breadd.toml,
//	then $XDG_RUNTIME_DIR/bread/breadd.sock (falling back to /tmp/bread).
package main

import (
	"bufio"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"time"
)

// Event is a bread event as returned by events.replay (bread_shared::BreadEvent).
type Event struct {
	Event     string          `json:"event"`
	Timestamp int64           `json:"timestamp"`
	Source    json.RawMessage `json:"source"`
	Data      json.RawMessage `json:"data"`
	ID        string          `json:"id"`
	CausedBy  *string         `json:"caused_by"`
}

type ipcRequest struct {
	ID     string `json:"id"`
	Method string `json:"method"`
	Params any    `json:"params,omitempty"`
}

type ipcResponse struct {
	ID     string          `json:"id"`
	Result json.RawMessage `json:"result"`
	Error  *string         `json:"error"`
}

// Client talks to one breadd socket. It opens a fresh connection per call:
// bread's IPC is request/response and calls are rare, so there is no reason
// to hold a connection open (crustd's client makes the same choice).
type Client struct {
	Socket  string
	Timeout time.Duration
}

var reqID atomic.Uint64

func NewClient() *Client {
	return &Client{Socket: ResolveSocketPath(), Timeout: 5 * time.Second}
}

// ResolveSocketPath finds the daemon socket the same way bread's own
// binaries do, so this server works with a custom `[daemon] socket_path`.
func ResolveSocketPath() string {
	for _, env := range []string{"BREAD_SOCKET_PATH", "BREADD_SOCKET"} {
		if v := strings.TrimSpace(os.Getenv(env)); v != "" {
			return expandHome(v)
		}
	}
	if home, err := os.UserHomeDir(); err == nil {
		if raw, err := os.ReadFile(filepath.Join(home, ".config", "bread", "breadd.toml")); err == nil {
			if p := socketPathFromTOML(string(raw)); p != "" {
				return expandHome(p)
			}
		}
	}
	runtimeDir := os.Getenv("XDG_RUNTIME_DIR")
	if runtimeDir == "" {
		runtimeDir = "/tmp"
	}
	return filepath.Join(runtimeDir, "bread", "breadd.sock")
}

// socketPathFromTOML pulls socket_path out of the [daemon] table with a
// deliberately tiny scanner: bread only ever writes a flat table of scalars
// there, and we never want a TOML dependency on the launch path.
func socketPathFromTOML(raw string) string {
	section := ""
	for _, line := range strings.Split(raw, "\n") {
		line = strings.TrimSpace(line)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		if strings.HasPrefix(line, "[") && strings.HasSuffix(line, "]") {
			section = strings.TrimSpace(line[1 : len(line)-1])
			continue
		}
		if section != "daemon" {
			continue
		}
		key, value, ok := strings.Cut(line, "=")
		if !ok || strings.TrimSpace(key) != "socket_path" {
			continue
		}
		value = strings.TrimSpace(value)
		if i := strings.Index(value, " #"); i >= 0 { // trailing comment
			value = strings.TrimSpace(value[:i])
		}
		if unquoted, err := strconv.Unquote(value); err == nil {
			return unquoted
		}
		return strings.Trim(value, `"'`)
	}
	return ""
}

func expandHome(p string) string {
	if !strings.HasPrefix(p, "~") {
		return p
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return p
	}
	if p == "~" {
		return home
	}
	if strings.HasPrefix(p, "~/") {
		return filepath.Join(home, p[2:])
	}
	return p
}

// Call runs one IPC method and decodes its result into out (if non-nil).
func (c *Client) Call(method string, params any, out any) error {
	conn, err := net.DialTimeout("unix", c.Socket, c.Timeout)
	if err != nil {
		return fmt.Errorf("cannot reach breadd at %s (%v); is the daemon running? try `bread ping`", c.Socket, err)
	}
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(c.Timeout))

	req := ipcRequest{ID: strconv.FormatUint(reqID.Add(1), 10), Method: method, Params: params}
	line, err := json.Marshal(req)
	if err != nil {
		return err
	}
	if _, err := conn.Write(append(line, '\n')); err != nil {
		return fmt.Errorf("writing to breadd: %w", err)
	}

	reader := bufio.NewReader(io.LimitReader(conn, 32<<20))
	raw, err := reader.ReadBytes('\n')
	if err != nil && !errors.Is(err, io.EOF) {
		return fmt.Errorf("reading reply from breadd: %w", err)
	}
	var resp ipcResponse
	if err := json.Unmarshal(raw, &resp); err != nil {
		return fmt.Errorf("unparseable reply from breadd: %w", err)
	}
	if resp.Error != nil {
		return fmt.Errorf("breadd rejected %s: %s", method, *resp.Error)
	}
	if out == nil || len(resp.Result) == 0 || string(resp.Result) == "null" {
		return nil
	}
	if err := json.Unmarshal(resp.Result, out); err != nil {
		return fmt.Errorf("decoding %s result: %w", method, err)
	}
	return nil
}

// CallRaw is Call without a decode target, for callers that want the raw JSON.
func (c *Client) CallRaw(method string, params any) (json.RawMessage, error) {
	var raw json.RawMessage
	if err := c.Call(method, params, &raw); err != nil {
		return nil, err
	}
	return raw, nil
}
