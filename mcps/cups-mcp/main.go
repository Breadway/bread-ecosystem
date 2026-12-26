package main

// cups-printer-mcp: a stdio MCP server that lets a desktop companion drive
// the local CUPS printer. Protocol: MCP 2025-06-18 over newline-delimited
// JSON-RPC 2.0 (Content-Length framing is also accepted).

import (
	"bufio"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"strconv"
	"strings"
	"time"
)

const (
	serverName    = "cups-printer-mcp"
	serverTitle   = "CUPS Printer"
	serverVersion = "1.0.0"
)

var supportedVersions = []string{"2025-06-18", "2025-03-26", "2024-11-05"}

type rpcRequest struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id,omitempty"`
	Method  string          `json:"method"`
	Params  json.RawMessage `json:"params,omitempty"`
}

type rpcError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
	Data    string `json:"data,omitempty"`
}

type rpcResponse struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id"`
	Result  any             `json:"result,omitempty"`
	Error   *rpcError       `json:"error,omitempty"`
}

func main() {
	if len(os.Args) > 1 {
		switch os.Args[1] {
		case "--version", "-version", "version":
			fmt.Printf("%s %s\n", serverName, serverVersion)
			return
		case "--help", "-h", "help":
			fmt.Printf("%s %s - MCP server for CUPS printers (stdio)\n\n", serverName, serverVersion)
			fmt.Println("Run with no arguments and speak MCP JSON-RPC on stdin/stdout.")
			fmt.Println("Environment: CUPS_SERVER (socket path or host:port), CUPS_MCP_TIMEOUT (e.g. 8s).")
			return
		}
	}

	client := NewClient()
	in := bufio.NewReaderSize(os.Stdin, 1<<20)
	out := bufio.NewWriter(os.Stdout)
	defer out.Flush()

	for {
		raw, err := readMessage(in)
		if err != nil {
			if err != io.EOF {
				logf("read error: %v", err)
			}
			return
		}
		if len(strings.TrimSpace(string(raw))) == 0 {
			continue
		}

		var req rpcRequest
		dec := json.NewDecoder(strings.NewReader(string(raw)))
		if err := dec.Decode(&req); err != nil {
			writeResponse(out, rpcResponse{
				JSONRPC: "2.0",
				ID:      json.RawMessage("null"),
				Error:   &rpcError{Code: -32700, Message: "parse error: " + err.Error()},
			})
			continue
		}
		if req.Method == "" {
			if len(req.ID) > 0 {
				writeResponse(out, rpcResponse{
					JSONRPC: "2.0", ID: req.ID,
					Error: &rpcError{Code: -32600, Message: "invalid request: missing method"},
				})
			}
			continue
		}

		result, rerr := handle(client, &req)
		isNotification := len(req.ID) == 0 || string(req.ID) == "null"
		if isNotification {
			continue
		}
		resp := rpcResponse{JSONRPC: "2.0", ID: req.ID}
		if rerr != nil {
			resp.Error = rerr
		} else {
			resp.Result = result
		}
		writeResponse(out, resp)
	}
}

func writeResponse(out *bufio.Writer, r rpcResponse) {
	b, err := json.Marshal(r)
	if err != nil {
		logf("marshal error: %v", err)
		return
	}
	out.Write(b)
	out.WriteByte('\n')
	out.Flush()
}

// handle dispatches one JSON-RPC message.
func handle(client *Client, req *rpcRequest) (result any, rerr *rpcError) {
	defer func() {
		if rec := recover(); rec != nil {
			logf("panic handling %s: %v", req.Method, rec)
			rerr = &rpcError{Code: -32603, Message: fmt.Sprintf("internal error: %v", rec)}
		}
	}()

	switch req.Method {
	case "initialize":
		return initializeResult(req.Params), nil

	case "notifications/initialized", "notifications/cancelled", "initialized":
		return nil, nil

	case "ping":
		return map[string]any{}, nil

	case "logging/setLevel":
		return map[string]any{}, nil

	case "tools/list":
		return map[string]any{"tools": toolList()}, nil

	case "tools/call":
		var p struct {
			Name      string          `json:"name"`
			Arguments json.RawMessage `json:"arguments"`
		}
		if err := json.Unmarshal(req.Params, &p); err != nil {
			return nil, &rpcError{Code: -32602, Message: "invalid tools/call params: " + err.Error()}
		}
		if strings.TrimSpace(p.Name) == "" {
			return nil, &rpcError{Code: -32602, Message: "tools/call needs a tool name"}
		}
		args := map[string]any{}
		if len(p.Arguments) > 0 && string(p.Arguments) != "null" {
			dec := json.NewDecoder(strings.NewReader(string(p.Arguments)))
			dec.UseNumber()
			if err := dec.Decode(&args); err != nil {
				return nil, &rpcError{Code: -32602, Message: "invalid tool arguments: " + err.Error()}
			}
		}
		res := runTool(client, p.Name, args)
		if res.err {
			logf("tool %s: %s", p.Name, res.text)
		}
		out := map[string]any{
			"content": []map[string]any{{"type": "text", "text": res.text}},
		}
		if res.data != nil {
			out["structuredContent"] = res.data
		}
		if res.err {
			out["isError"] = true
		}
		return out, nil

	case "resources/list":
		return map[string]any{"resources": []any{}}, nil

	case "prompts/list":
		return map[string]any{"prompts": []any{}}, nil
	}

	return nil, &rpcError{Code: -32601, Message: "method not found: " + req.Method}
}

func initializeResult(params json.RawMessage) map[string]any {
	version := supportedVersions[0]
	var p struct {
		ProtocolVersion string `json:"protocolVersion"`
	}
	if len(params) > 0 {
		_ = json.Unmarshal(params, &p)
	}
	for _, v := range supportedVersions {
		if p.ProtocolVersion == v {
			version = v
			break
		}
	}
	return map[string]any{
		"protocolVersion": version,
		"capabilities": map[string]any{
			"tools":   map[string]any{"listChanged": false},
			"logging": map[string]any{},
		},
		"serverInfo": map[string]any{
			"name":    serverName,
			"title":   serverTitle,
			"version": serverVersion,
		},
		"instructions": "Controls the local CUPS printers (default: " +
			"the CUPS default queue). Read first with list_printers or get_printer_status; " +
			"print_file prints a real page unless dry_run is true; list_jobs shows the queue; " +
			"cancel_job cancels by id; pause/resume and accept/reject change queue state.",
	}
}

// readMessage reads one JSON message, accepting both newline-delimited
// JSON (the MCP stdio convention) and Content-Length framing.
func readMessage(br *bufio.Reader) ([]byte, error) {
	for {
		line, err := br.ReadString('\n')
		if err != nil {
			if err == io.EOF && strings.TrimSpace(line) != "" {
				return []byte(strings.TrimRight(line, "\r\n")), nil
			}
			return nil, err
		}
		trimmed := strings.TrimRight(line, "\r\n")
		if strings.TrimSpace(trimmed) == "" {
			continue
		}
		if strings.HasPrefix(strings.ToLower(trimmed), "content-length:") {
			n, cerr := strconv.Atoi(strings.TrimSpace(trimmed[len("content-length:"):]))
			if cerr != nil || n <= 0 {
				return nil, fmt.Errorf("bad Content-Length header %q", trimmed)
			}
			// Consume remaining headers up to the blank line.
			for {
				h, herr := br.ReadString('\n')
				if herr != nil {
					return nil, herr
				}
				if strings.TrimSpace(h) == "" {
					break
				}
			}
			buf := make([]byte, n)
			if _, rerr := io.ReadFull(br, buf); rerr != nil {
				return nil, rerr
			}
			return buf, nil
		}
		return []byte(trimmed), nil
	}
}

func logf(format string, args ...any) {
	if os.Getenv("CUPS_MCP_DEBUG") == "" {
		return
	}
	fmt.Fprintf(os.Stderr, "[%s] %s\n", serverName, fmt.Sprintf(format, args...))
}

func timeUnix(sec int64) string {
	return time.Unix(sec, 0).Format("2006-01-02 15:04:05 MST")
}
