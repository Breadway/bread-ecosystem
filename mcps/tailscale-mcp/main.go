// Command tailscale-mcp is a read-only Model Context Protocol (MCP) server
// that exposes breadway's local Tailscale node and tailnet over stdio.
//
// It shells out to the `tailscale` CLI (--json output where available) and
// never mutates Tailscale state: no up/down, no exit-node selection, no
// serve/funnel changes. Those are deliberately out of scope.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"os"
	"os/signal"
	"strings"
	"syscall"
)

const (
	serverName    = "tailscale-mcp"
	serverVersion = "1.0.0"
)

// Protocol revisions this server speaks. We echo the client's revision when
// it is one we know, otherwise we answer with the newest one we implement.
var supportedProtocols = []string{"2025-06-18", "2025-03-26", "2024-11-05"}

const instructions = `Read-only access to this machine's Tailscale node and tailnet.

This server never changes Tailscale state: it cannot bring the interface up or
down, choose an exit node, or add serve/funnel config. Everything it exposes is
inspection only.

Typical flow: call tailscale_status to see whether this machine's Tailscale is
up and which tailnet it is on, tailscale_list_devices to see the devices
(Hestia, phones, other boxes), tailscale_ping to check reachability and see
whether traffic goes direct or via DERP, tailscale_whois to attribute an IP to
a device and a person, tailscale_netcheck for NAT/connectivity conditions, and
tailscale_dns_status for MagicDNS settings.`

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
	ID      json.RawMessage `json:"id,omitempty"`
	Result  any             `json:"result,omitempty"`
	Error   *rpcError       `json:"error,omitempty"`
}

type server struct {
	enc *json.Encoder
	log *log.Logger
}

func main() {
	showVersion := flag.Bool("version", false, "print version and exit")
	flag.Usage = func() {
		fmt.Fprintf(os.Stderr, "usage: %s [-version]\n\nMCP server (stdio) for the local Tailscale CLI.\n", os.Args[0])
	}
	flag.Parse()

	if *showVersion {
		fmt.Printf("%s %s\n", serverName, serverVersion)
		return
	}

	// stdout is the protocol channel: logs must never go there.
	l := log.New(os.Stderr, "tailscale-mcp: ", log.LstdFlags)
	s := &server{enc: json.NewEncoder(os.Stdout), log: l}

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	if err := s.serve(ctx, os.Stdin); err != nil && !errors.Is(err, io.EOF) {
		l.Printf("fatal: %v", err)
		os.Exit(1)
	}
}

// serve reads newline-delimited (or whitespace-separated) JSON-RPC messages
// from r until EOF, answering each request. Notifications get no reply.
func (s *server) serve(ctx context.Context, r io.Reader) error {
	dec := json.NewDecoder(r)
	for {
		var req rpcRequest
		if err := dec.Decode(&req); err != nil {
			if errors.Is(err, io.EOF) {
				return nil
			}
			if errors.Is(err, context.Canceled) {
				return nil
			}
			// Bad frame: report and keep the stream alive if possible.
			s.log.Printf("decode error: %v", err)
			continue
		}
		if req.Method == "" {
			continue
		}
		isNotification := len(req.ID) == 0 || string(req.ID) == "null"
		if isNotification {
			// notifications/initialized, notifications/cancelled, etc.
			continue
		}
		s.handle(ctx, req)
	}
}

func (s *server) handle(ctx context.Context, req rpcRequest) {
	result, rerr := s.dispatch(ctx, req)
	resp := rpcResponse{JSONRPC: "2.0", ID: req.ID}
	if rerr != nil {
		resp.Error = rerr
	} else {
		resp.Result = result
	}
	if err := s.enc.Encode(resp); err != nil {
		s.log.Printf("write error: %v", err)
	}
}

func (s *server) dispatch(ctx context.Context, req rpcRequest) (any, *rpcError) {
	switch req.Method {
	case "initialize":
		var p struct {
			ProtocolVersion string `json:"protocolVersion"`
		}
		_ = json.Unmarshal(req.Params, &p)
		version := supportedProtocols[0]
		for _, v := range supportedProtocols {
			if v == p.ProtocolVersion {
				version = v
				break
			}
		}
		return map[string]any{
			"protocolVersion": version,
			"capabilities": map[string]any{
				"tools": map[string]any{"listChanged": false},
			},
			"serverInfo":   map[string]any{"name": serverName, "title": "Tailscale", "version": serverVersion},
			"instructions": instructions,
		}, nil

	case "ping":
		return map[string]any{}, nil

	case "tools/list":
		return map[string]any{"tools": toolDefinitions()}, nil

	case "tools/call":
		var p struct {
			Name      string          `json:"name"`
			Arguments json.RawMessage `json:"arguments"`
		}
		if err := json.Unmarshal(req.Params, &p); err != nil {
			return nil, &rpcError{Code: -32602, Message: "invalid params: " + err.Error()}
		}
		t := lookupTool(p.Name)
		if t == nil {
			return nil, &rpcError{Code: -32602, Message: "unknown tool: " + p.Name}
		}
		args := p.Arguments
		if len(args) == 0 || string(args) == "null" {
			args = json.RawMessage("{}")
		}
		text, err := t.invoke(ctx, args)
		if err != nil {
			return map[string]any{
				"content": []map[string]any{{"type": "text", "text": err.Error()}},
				"isError": true,
			}, nil
		}
		return map[string]any{
			"content": []map[string]any{{"type": "text", "text": text}},
			"isError": false,
		}, nil

	case "resources/list":
		return map[string]any{"resources": []any{}}, nil
	case "prompts/list":
		return map[string]any{"prompts": []any{}}, nil
	}

	return nil, &rpcError{Code: -32601, Message: "method not found: " + req.Method}
}

// pretty formats v as indented JSON for a tool's text content.
func pretty(v any) string {
	b, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return fmt.Sprintf("{\"error\":%q}", err.Error())
	}
	return string(b)
}

func trimSpace(s string) string { return strings.TrimSpace(s) }
