// tools.go: the MCP tool surface.
//
// Read-only tools:  bread_health, bread_modules, bread_events, bread_presence,
//
//	bread_state, bread_profiles
//
// Write tool:       bread_publish_event   (injects an event onto the live bus)
//
// The split is enforced in the schemas (annotations.readOnlyHint) and in code:
// BREAD_MCP_READ_ONLY=1 removes the write tool from tools/list entirely.
package main

import (
	"encoding/json"
	"fmt"
	"sort"
	"strings"
	"time"
)

type tool struct {
	Name        string         `json:"name"`
	Description string         `json:"description"`
	InputSchema map[string]any `json:"inputSchema"`
	Annotations map[string]any `json:"annotations,omitempty"`
}

const schemaTypeObject = "object"

func readOnlyTool(name, description string, props map[string]any, required ...string) tool {
	schema := map[string]any{
		"type":                 schemaTypeObject,
		"properties":           props,
		"additionalProperties": false,
	}
	if len(required) > 0 {
		schema["required"] = required
	}
	return tool{
		Name:        name,
		Description: description,
		InputSchema: schema,
		Annotations: map[string]any{
			"title":        name,
			"readOnlyHint": true,
		},
	}
}

func prop(typ, desc string) map[string]any {
	return map[string]any{"type": typ, "description": desc}
}

func toolDefinitions(readOnly bool) []tool {
	tools := []tool{
		readOnlyTool("bread_health",
			"Check the bread daemon: version, uptime, PID, API version, adapter status and socket path. "+
				"Start here if another tool fails with a connection error.",
			map[string]any{}),

		readOnlyTool("bread_modules",
			"List the Lua modules breadd currently has loaded, with their status (loaded/disabled/error), "+
				"whether they are built-in, and any last_error.",
			map[string]any{
				"status": prop("string", "Optional filter: only return modules with this status (e.g. \"loaded\", \"disabled\")."),
			}),

		readOnlyTool("bread_events",
			"List recent events from bread's event bus (the daemon's replay buffer: the last 1000 events), "+
				"newest first, with names, timestamps, sources and payloads. Use the pattern parameter to filter "+
				"with bread's own glob syntax: '*' within one segment, '**' across segments, '?' one character.",
			map[string]any{
				"since_ms":     map[string]any{"type": "number", "description": "Window to replay, in milliseconds. Default 60000 (1 minute).", "minimum": 0, "maximum": 3600000},
				"pattern":      prop("string", "Optional event-name glob, e.g. \"bread.presence.**\" or \"bread.device.*.connected\"."),
				"limit":        map[string]any{"type": "number", "description": "Maximum events to return. Default 50, max 1000.", "minimum": 1, "maximum": 1000},
				"include_data": map[string]any{"type": "boolean", "description": "Include each event's JSON payload. Default true."},
			}),

		readOnlyTool("bread_presence",
			"Read whether breadway is at the machine right now, derived from crustd's "+
				"bread.presence.changed events on bread's bus. breadd keeps no presence field in RuntimeState, "+
				"so this reads the daemon's event replay buffer and reports the last change it can see.",
			map[string]any{
				"window_ms": map[string]any{"type": "number", "description": "How far back to search, in milliseconds. Default 3600000 (1 hour).", "minimum": 0, "maximum": 3600000},
			}),

		readOnlyTool("bread_state",
			"Read bread's runtime state: either the whole state dump (monitors, workspaces, devices, power, "+
				"network, profile, modules, widgets, workflows, active_window, active_workspace) or one dotted path.",
			map[string]any{
				"key": prop("string", "Optional dotted path, e.g. \"power\", \"network\", \"monitors\", \"profile.active\". Omit for the full dump."),
			}),

		readOnlyTool("bread_profiles",
			"List bread's automation profiles and which one is active.",
			map[string]any{}),
	}

	if !readOnly {
		tools = append(tools, tool{
			Name: "bread_publish_event",
			Description: "WRITE: inject one event onto bread's live event bus, where real Lua modules and " +
				"rules.toml rules can act on it (switch profiles, run commands, send notifications). " +
				"Defaults to dry_run=true, which validates and shows the exact IPC request without sending " +
				"anything. Set dry_run=false to actually publish. Adapter-owned namespaces " +
				"(power, hyprland, device, network, ...) are refused because breadd itself rejects them; " +
				"custom names and well-formed bread.command.<app>.<verb> names are accepted.",
			InputSchema: map[string]any{
				"type": schemaTypeObject,
				"properties": map[string]any{
					"name":                 prop("string", "Event name, e.g. \"bread.custom.hello\" or \"myapp.test\"."),
					"data":                 map[string]any{"type": "object", "description": "JSON object payload. Default {}."},
					"dry_run":              map[string]any{"type": "boolean", "description": "Default true: validate and show the request without publishing. Set false to really emit."},
					"allow_command_events": map[string]any{"type": "boolean", "description": "Required true to publish bread.command.<known-app>.<verb>, which asks another app to act."},
				},
				"required":             []string{"name"},
				"additionalProperties": false,
			},
			Annotations: map[string]any{
				"title":           "Publish a bread event",
				"readOnlyHint":    false,
				"destructiveHint": true,
			},
		})
	}
	return tools
}

// ---- dispatch -------------------------------------------------------------

type callParams struct {
	Name      string          `json:"name"`
	Arguments json.RawMessage `json:"arguments"`
}

func (s *server) callTool(raw json.RawMessage) (map[string]any, error) {
	var p callParams
	if err := json.Unmarshal(raw, &p); err != nil {
		return nil, fmt.Errorf("invalid tools/call params: %w", err)
	}
	args := map[string]any{}
	if len(p.Arguments) > 0 && string(p.Arguments) != "null" {
		if err := json.Unmarshal(p.Arguments, &args); err != nil {
			return nil, fmt.Errorf("arguments must be a JSON object: %w", err)
		}
	}

	switch p.Name {
	case "bread_health":
		return s.toolHealth(args)
	case "bread_modules":
		return s.toolModules(args)
	case "bread_events":
		return s.toolEvents(args)
	case "bread_presence":
		return s.toolPresence(args)
	case "bread_state":
		return s.toolState(args)
	case "bread_profiles":
		return s.toolProfiles(args)
	case "bread_publish_event":
		if s.readOnly {
			return nil, fmt.Errorf("bread_publish_event is disabled: this server was started with BREAD_MCP_READ_ONLY=1")
		}
		return s.toolPublish(args)
	default:
		return nil, fmt.Errorf("unknown tool %q", p.Name)
	}
}

// ---- read-only handlers ---------------------------------------------------

func (s *server) toolHealth(args map[string]any) (map[string]any, error) {
	var health map[string]any
	if err := s.client.Call("health", nil, &health); err != nil {
		return nil, err
	}
	return jsonResult(map[string]any{
		"reachable":     true,
		"socket":        s.client.Socket,
		"version":       health["version"],
		"api_version":   health["api_version"],
		"uptime_ms":     health["uptime_ms"],
		"pid":           health["pid"],
		"adapters":      health["adapters"],
		"subscriptions": health["subscriptions"],
		"recent_errors": health["recent_errors"],
		"module_count":  lenOf(health["modules"]),
	})
}

func (s *server) toolModules(args map[string]any) (map[string]any, error) {
	var mods []map[string]any
	if err := s.client.Call("modules.list", nil, &mods); err != nil {
		return nil, err
	}
	filter := strings.TrimSpace(stringArg(args, "status"))
	byStatus := map[string]int{}
	kept := make([]map[string]any, 0, len(mods))
	for _, m := range mods {
		status, _ := m["status"].(string)
		byStatus[status]++
		if filter == "" || status == filter {
			kept = append(kept, m)
		}
	}
	if kept == nil {
		kept = []map[string]any{}
	}
	sort.SliceStable(kept, func(i, j int) bool {
		return fmt.Sprint(kept[i]["name"]) < fmt.Sprint(kept[j]["name"])
	})
	return jsonResult(map[string]any{
		"socket":    s.client.Socket,
		"count":     len(kept),
		"total":     len(mods),
		"by_status": byStatus,
		"filter":    filter,
		"modules":   kept,
	})
}

func (s *server) toolEvents(args map[string]any) (map[string]any, error) {
	sinceMs, err := intArg(args, "since_ms", 60000, 0, 3600000)
	if err != nil {
		return nil, err
	}
	limit, err := intArg(args, "limit", 50, 1, 1000)
	if err != nil {
		return nil, err
	}
	pattern := strings.TrimSpace(stringArg(args, "pattern"))
	includeData := boolArgDefault(args, "include_data", true)

	events, err := s.replay(sinceMs)
	if err != nil {
		return nil, err
	}
	matched := make([]Event, 0, len(events))
	for _, e := range events {
		if pattern != "" && !matchesPattern(pattern, e.Event) {
			continue
		}
		matched = append(matched, e)
	}
	// Newest first: the buffer is in publish order.
	out := make([]map[string]any, 0, limit)
	for i := len(matched) - 1; i >= 0 && len(out) < limit; i-- {
		e := matched[i]
		item := map[string]any{
			"event":     e.Event,
			"timestamp": e.Timestamp,
			"time":      time.UnixMilli(e.Timestamp).Format(time.RFC3339Nano),
			"age_ms":    time.Now().UnixMilli() - e.Timestamp,
			"source":    e.Source,
			"id":        e.ID,
			"caused_by": e.CausedBy,
		}
		if includeData {
			var data any
			_ = json.Unmarshal(e.Data, &data)
			item["data"] = data
		}
		out = append(out, item)
	}
	return jsonResult(map[string]any{
		"socket":         s.client.Socket,
		"since_ms":       sinceMs,
		"pattern":        pattern,
		"buffer_total":   len(events),
		"buffer_span_ms": bufferSpanMs(events),
		"matched":        len(matched),
		"returned":       len(out),
		"note":           "breadd's replay buffer holds the last 1000 events; a long window can still return fewer.",
		"events":         out,
	})
}

func (s *server) toolPresence(args map[string]any) (map[string]any, error) {
	windowMs, err := intArg(args, "window_ms", 3600000, 0, 3600000)
	if err != nil {
		return nil, err
	}
	events, err := s.replay(windowMs)
	if err != nil {
		return nil, err
	}

	var changes []Event
	for _, e := range events {
		if e.Event == "bread.presence" || strings.HasPrefix(e.Event, "bread.presence.") {
			changes = append(changes, e)
		}
	}

	result := map[string]any{
		"socket":          s.client.Socket,
		"window_ms":       windowMs,
		"crustd_running":  processRunning("crustd"),
		"presence_events": len(changes),
		"buffer_total":    len(events),
		"buffer_span_ms":  bufferSpanMs(events),
		"state":           "unknown",
		"note": "breadd does not keep presence in RuntimeState; this is derived from crustd's " +
			"bread.presence.changed events in the daemon's replay buffer (last 1000 events).",
	}

	if len(changes) == 0 {
		result["detail"] = "No bread.presence.changed event in the replay buffer. crustd may be stopped, " +
			"or presence has not changed inside the window. Treat this as unknown, not absent."
		return jsonResult(result)
	}

	last := changes[len(changes)-1]
	var payload struct {
		State string `json:"state"`
	}
	_ = json.Unmarshal(last.Data, &payload)
	if payload.State != "" {
		result["state"] = payload.State
	}
	result["last_change"] = map[string]any{
		"event":     last.Event,
		"timestamp": last.Timestamp,
		"time":      time.UnixMilli(last.Timestamp).Format(time.RFC3339Nano),
		"age_ms":    time.Now().UnixMilli() - last.Timestamp,
		"data":      json.RawMessage(last.Data),
		"source":    anyJSON(last.Source),
	}
	recent := make([]map[string]any, 0, 10)
	for i := len(changes) - 1; i >= 0 && len(recent) < 10; i-- {
		recent = append(recent, map[string]any{
			"event":     changes[i].Event,
			"timestamp": changes[i].Timestamp,
			"data":      json.RawMessage(changes[i].Data),
		})
	}
	result["recent_changes"] = recent
	return jsonResult(result)
}

func (s *server) toolState(args map[string]any) (map[string]any, error) {
	key := strings.TrimSpace(stringArg(args, "key"))
	if key != "" {
		var value any
		if err := s.client.Call("state.get", map[string]any{"key": key}, &value); err != nil {
			return nil, err
		}
		return jsonResult(map[string]any{"socket": s.client.Socket, "key": key, "value": value})
	}
	var dump map[string]any
	if err := s.client.Call("state.dump", nil, &dump); err != nil {
		return nil, err
	}
	keys := make([]string, 0, len(dump))
	for k := range dump {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return jsonResult(map[string]any{
		"socket":         s.client.Socket,
		"top_level_keys": keys,
		"state":          dump,
	})
}

func (s *server) toolProfiles(args map[string]any) (map[string]any, error) {
	var profile any
	if err := s.client.Call("profile.list", nil, &profile); err != nil {
		return nil, err
	}
	return jsonResult(map[string]any{"socket": s.client.Socket, "profile": profile})
}

// ---- the one write tool ---------------------------------------------------

// Namespaces breadd treats as adapter-owned: an unsourced IPC emit using one
// of these is rejected by the daemon itself (bread_shared::apps::RESERVED_DOMAINS).
var reservedDomains = map[string]bool{
	"terminal": true, "git": true, "hyprland": true, "device": true, "power": true,
	"network": true, "service": true, "container": true, "project": true, "remote": true,
	"system": true, "profile": true, "notify": true, "command": true, "workflow": true,
	"bluetooth": true, "workspace": true, "window": true, "monitor": true, "module": true,
	"state": true, "widget": true, "reload": true, "bug": true,
}

// Registered sibling bread* apps (bread_shared::apps::KNOWN_APPS).
var knownApps = map[string]bool{
	"clip": true, "pad": true, "bar": true, "box": true, "lock": true, "mon": true,
	"paper": true, "search": true, "shot": true, "arr": true, "crumbs": true,
	"help": true, "bakery": true, "cast": true,
}

func (s *server) toolPublish(args map[string]any) (map[string]any, error) {
	name := strings.TrimSpace(stringArg(args, "name"))
	if name == "" {
		return nil, fmt.Errorf("name is required")
	}
	if strings.ContainsAny(name, " \t\n\r") {
		return nil, fmt.Errorf("event name %q must not contain whitespace", name)
	}
	if strings.HasSuffix(name, ".") || strings.Contains(name, "..") {
		return nil, fmt.Errorf("event name %q has an empty segment", name)
	}

	data := map[string]any{}
	if raw, ok := args["data"]; ok && raw != nil {
		obj, ok := raw.(map[string]any)
		if !ok {
			return nil, fmt.Errorf("data must be a JSON object")
		}
		data = obj
	}
	dryRun := boolArgDefault(args, "dry_run", true)
	allowCommand := boolArgDefault(args, "allow_command_events", false)

	domain := ""
	if strings.HasPrefix(name, "bread.") {
		domain = strings.SplitN(strings.TrimPrefix(name, "bread."), ".", 2)[0]
	}

	warnings := []string{}
	if reservedDomains[domain] {
		if domain != "command" {
			return nil, fmt.Errorf("refusing to publish %q: %q is an adapter-owned namespace "+
				"(bread rejects unsourced emits there too, so this would fail at the daemon); "+
				"pick a custom name such as \"bread.custom.%s\"", name, domain, strings.Join(strings.Split(name, ".")[1:], "."))
		}
		if !validCommandEvent(name) {
			return nil, fmt.Errorf("refusing to publish %q: command events must be bread.command.<known-app>.<verb> "+
				"with a registered app id", name)
		}
		if !allowCommand {
			return nil, fmt.Errorf("refusing to publish %q: set allow_command_events=true to ask another app to act", name)
		}
		warnings = append(warnings, "this is a command to another bread app and may make it do something")
	}
	if domain == "presence" {
		warnings = append(warnings, "bread.presence.* is published by crustd; injecting one looks like a real presence change to every subscriber")
	}

	request := map[string]any{
		"id":     "bread-mcp",
		"method": "emit",
		"params": map[string]any{"event": name, "data": data},
	}
	if dryRun {
		return jsonResult(map[string]any{
			"published":  false,
			"dry_run":    true,
			"socket":     s.client.Socket,
			"would_send": request,
			"warnings":   warnings,
			"hint":       "pass dry_run=false to actually publish this event onto the live bus",
		})
	}

	var ack map[string]any
	if err := s.client.Call("emit", map[string]any{"event": name, "data": data}, &ack); err != nil {
		return nil, err
	}
	emitted, _ := ack["emitted"].(bool)
	return jsonResult(map[string]any{
		"published":       emitted,
		"dry_run":         false,
		"socket":          s.client.Socket,
		"event":           name,
		"data":            data,
		"daemon_response": ack,
		"warnings":        warnings,
	})
}

// validCommandEvent mirrors bread_shared::apps::validate_command_event.
func validCommandEvent(name string) bool {
	rest, ok := strings.CutPrefix(name, "bread.command.")
	if !ok {
		return false
	}
	app, verb, ok := strings.Cut(rest, ".")
	return ok && knownApps[app] && verb != ""
}

// ---- helpers --------------------------------------------------------------

func (s *server) replay(sinceMs int) ([]Event, error) {
	var events []Event
	if err := s.client.Call("events.replay", map[string]any{"since_ms": sinceMs}, &events); err != nil {
		return nil, err
	}
	return events, nil
}

// bufferSpanMs is how far back the replay buffer actually reaches, so callers
// can tell "nothing happened" from "the buffer no longer covers that window".
func bufferSpanMs(events []Event) int64 {
	if len(events) == 0 {
		return 0
	}
	return time.Now().UnixMilli() - events[0].Timestamp
}

func jsonResult(v any) (map[string]any, error) {
	text, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return nil, err
	}
	return map[string]any{
		"content":           []map[string]any{{"type": "text", "text": string(text)}},
		"structuredContent": v,
	}, nil
}

// anyJSON decodes a raw JSON value for embedding in a result. bread's
// AdapterSource is either a plain string ("power", "manual") or an object for
// sibling apps ({"app":"clip"}), so it is kept as raw JSON all the way through.
func anyJSON(raw json.RawMessage) any {
	if len(raw) == 0 {
		return nil
	}
	var v any
	if err := json.Unmarshal(raw, &v); err != nil {
		return string(raw)
	}
	return v
}

func stringArg(args map[string]any, key string) string {
	v, _ := args[key].(string)
	return v
}

func boolArgDefault(args map[string]any, key string, def bool) bool {
	v, ok := args[key].(bool)
	if !ok {
		return def
	}
	return v
}

func intArg(args map[string]any, key string, def, min, max int) (int, error) {
	raw, ok := args[key]
	if !ok || raw == nil {
		return def, nil
	}
	f, ok := raw.(float64)
	if !ok {
		return 0, fmt.Errorf("%s must be a number", key)
	}
	n := int(f)
	if n < min {
		n = min
	}
	if n > max {
		n = max
	}
	return n, nil
}

func lenOf(v any) int {
	if list, ok := v.([]any); ok {
		return len(list)
	}
	return 0
}
