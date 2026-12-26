package main

import (
	"context"
	"crypto/subtle"
	"flag"
	"fmt"
	"log"
	"net"
	"net/http"
	"os"
	"os/exec"
	"strings"
	"time"

	"github.com/mark3labs/mcp-go/mcp"
	"github.com/mark3labs/mcp-go/server"
)

func authenticated(token string, next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if len(token) < 32 || r.Header.Get("Origin") != "" || subtle.ConstantTimeCompare([]byte(r.Header.Get("Authorization")), []byte("Bearer "+token)) != 1 {
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		next.ServeHTTP(w, r)
	})
}

func main() {
	addr := flag.String("addr", "127.0.0.1:3100", "listen address")
	flag.Parse()
	host, _, err := net.SplitHostPort(*addr)
	if err != nil || !net.ParseIP(host).IsLoopback() {
		log.Fatal("use a loopback address behind an authenticated tunnel")
	}
	token := strings.TrimSpace(os.Getenv("MCP_AGENT_TOKEN"))
	if len(token) < 32 {
		log.Fatal("set MCP_AGENT_TOKEN to a random secret of at least 32 bytes")
	}
	os.Unsetenv("MCP_AGENT_TOKEN")

	hostname, _ := os.Hostname()

	s := server.NewMCPServer(
		fmt.Sprintf("agent@%s", hostname),
		"1.0.0",
		server.WithToolCapabilities(false),
	)

	descTool := fmt.Sprintf("Run a shell command on the remote %s host", hostname)

	s.AddTool(mcp.NewTool("bash",
		mcp.WithDescription(descTool),
		mcp.WithString("cmd", mcp.Required(), mcp.Description("Shell command to execute")),
	), func(ctx context.Context, req mcp.CallToolRequest) (*mcp.CallToolResult, error) {
		cmd, err := req.RequireString("cmd")
		if err != nil {
			return mcp.NewToolResultErrorFromErr("bad arguments", err), nil // note: nil for the 2nd return
		}
		out, err := exec.CommandContext(ctx, "bash", "-c", cmd).CombinedOutput()
		if err != nil {
			return mcp.NewToolResultText(fmt.Sprintf("error: %v\n%s", err, out)), nil
		}
		return mcp.NewToolResultText(string(out)), nil
	})

	descRead := fmt.Sprintf("Read a file on the remote %s host", hostname)

	s.AddTool(mcp.NewTool("read_file",
		mcp.WithDescription(descRead),
		mcp.WithString("path", mcp.Required(), mcp.Description("Absolute file path")),
	), func(ctx context.Context, req mcp.CallToolRequest) (*mcp.CallToolResult, error) {
		path, err := req.RequireString("path")
		if err != nil {
			return mcp.NewToolResultErrorFromErr("bad arguments", err), nil // note: nil for the 2nd return
		}
		data, err := os.ReadFile(path)
		if err != nil {
			return mcp.NewToolResultText(fmt.Sprintf("error: %v", err)), nil
		}
		return mcp.NewToolResultText(string(data)), nil
	})

	descWrite := fmt.Sprintf("Write a file on the remote %s host", hostname)

	s.AddTool(mcp.NewTool("write_file",
		mcp.WithDescription(descWrite),
		mcp.WithString("path", mcp.Required(), mcp.Description("Absolute file path")),
		mcp.WithString("content", mcp.Required(), mcp.Description("File content")),
	), func(ctx context.Context, req mcp.CallToolRequest) (*mcp.CallToolResult, error) {
		path, err := req.RequireString("path")
		if err != nil {
			return mcp.NewToolResultErrorFromErr("bad arguments", err), nil // note: nil for the 2nd return
		}
		content, err := req.RequireString("content")
		if err != nil {
			return mcp.NewToolResultErrorFromErr("bad arguments", err), nil // note: nil for the 2nd return
		}
		if err := os.WriteFile(path, []byte(content), 0644); err != nil {
			return mcp.NewToolResultText(fmt.Sprintf("error: %v", err)), nil
		}
		return mcp.NewToolResultText("ok"), nil
	})

	httpServer := server.NewSSEServer(s, server.WithBaseURL(fmt.Sprintf("http://%s", *addr)))
	listener := http.Server{Addr: *addr, Handler: authenticated(token, httpServer), ReadHeaderTimeout: 10 * time.Second}
	if err := listener.ListenAndServe(); err != nil {
		fmt.Fprintf(os.Stderr, "server error: %v\n", err)
		os.Exit(1)
	}
}
