// bread-mcp: an MCP server that lets a desktop companion read and drive
// bread, breadway's reactive automation daemon, over its own Unix-socket IPC.
//
// Transport: stdio, one JSON-RPC 2.0 message per line (MCP stdio framing).
// No third-party dependencies: `go build` works offline.
package main

import (
	"bufio"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
)

const serverName = "bread-mcp"
const serverVersion = "1.0.0"

// supportedProtocols are the MCP revisions this server speaks; we echo the
// client's own revision when it is one of ours, otherwise offer the newest.
var supportedProtocols = []string{"2024-11-05", "2025-03-26", "2025-06-18"}

type rpcRequest struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id,omitempty"`
	Method  string          `json:"method"`
	Params  json.RawMessage `json:"params,omitempty"`
}

type rpcError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
	Data    any    `json:"data,omitempty"`
}

type rpcResponse struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id"`
	Result  any             `json:"result,omitempty"`
	Error   *rpcError       `json:"error,omitempty"`
}

type server struct {
	client   *Client
	readOnly bool
	out      *bufio.Writer
}

func main() {
	readOnly := false
	switch strings.ToLower(strings.TrimSpace(os.Getenv("BREAD_MCP_READ_ONLY"))) {
	case "1", "true", "yes", "on":
		readOnly = true
	}

	s := &server{
		client:   NewClient(),
		readOnly: readOnly,
		out:      bufio.NewWriter(os.Stdout),
	}
	if os.Getenv("BREAD_MCP_DEBUG") != "" {
		fmt.Fprintf(os.Stderr, "bread-mcp: socket=%s read_only=%v\n", s.client.Socket, s.readOnly)
	}

	in := bufio.NewReaderSize(os.Stdin, 1<<20)
	for {
		line, err := in.ReadBytes('\n')
		if len(line) > 0 && strings.TrimSpace(string(line)) != "" {
			s.handleLine(line)
			s.out.Flush()
		}
		if err != nil {
			if !errors.Is(err, io.EOF) {
				fmt.Fprintf(os.Stderr, "bread-mcp: stdin: %v\n", err)
			}
			return
		}
	}
}

func (s *server) handleLine(line []byte) {
	var req rpcRequest
	if err := json.Unmarshal(line, &req); err != nil {
		s.writeError(json.RawMessage("null"), -32700, "parse error", nil)
		return
	}
	isNotification := len(req.ID) == 0

	switch req.Method {
	case "initialize":
		s.writeResult(req.ID, s.initialize(req.Params))
	case "notifications/initialized", "initialized", "notifications/cancelled":
		// Notifications get no reply.
	case "ping":
		s.writeResult(req.ID, map[string]any{})
	case "tools/list":
		s.writeResult(req.ID, map[string]any{"tools": toolDefinitions(s.readOnly)})
	case "tools/call":
		if isNotification {
			return
		}
		result, err := s.callTool(req.Params)
		if err != nil {
			// Tool-level failures are reports, not protocol errors: the model
			// should see the message and be able to react to it.
			s.writeResult(req.ID, toolError(err))
			return
		}
		s.writeResult(req.ID, result)
	default:
		if isNotification {
			return
		}
		s.writeError(req.ID, -32601, "method not found: "+req.Method, nil)
	}
}

func (s *server) initialize(params json.RawMessage) map[string]any {
	var p struct {
		ProtocolVersion string `json:"protocolVersion"`
	}
	_ = json.Unmarshal(params, &p)
	version := "2025-06-18"
	for _, v := range supportedProtocols {
		if v == p.ProtocolVersion {
			version = p.ProtocolVersion
			break
		}
	}
	return map[string]any{
		"protocolVersion": version,
		"capabilities": map[string]any{
			"tools": map[string]any{"listChanged": false},
		},
		"serverInfo": map[string]any{
			"name":    serverName,
			"version": serverVersion,
		},
		"instructions": "Tools for bread, breadway's reactive automation daemon. " +
			"Read-only tools (bread_health, bread_modules, bread_events, bread_presence, " +
			"bread_state, bread_profiles) talk to breadd over its Unix socket. " +
			"bread_publish_event is the only write tool: it injects an event onto the live " +
			"bus, where real Lua modules and rules.toml rules may act on it. It defaults to " +
			"dry_run=true and must be switched to dry_run=false deliberately.",
	}
}

func (s *server) writeResult(id json.RawMessage, result any) {
	if len(id) == 0 {
		id = json.RawMessage("null")
	}
	_ = json.NewEncoder(s.out).Encode(rpcResponse{JSONRPC: "2.0", ID: id, Result: result})
}

func (s *server) writeError(id json.RawMessage, code int, msg string, data any) {
	if len(id) == 0 {
		id = json.RawMessage("null")
	}
	_ = json.NewEncoder(s.out).Encode(rpcResponse{JSONRPC: "2.0", ID: id, Error: &rpcError{Code: code, Message: msg, Data: data}})
}

// toolError renders an error as a tool result with isError set, which is what
// MCP clients surface to the model instead of a transport failure.
func toolError(err error) map[string]any {
	return map[string]any{
		"content": []map[string]any{{"type": "text", "text": err.Error()}},
		"isError": true,
	}
}
