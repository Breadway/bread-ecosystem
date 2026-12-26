package main

// MCP tool definitions and handlers.

import (
	"encoding/json"
	"fmt"
	"strings"
)

type toolDef struct {
	Name        string         `json:"name"`
	Description string         `json:"description"`
	InputSchema map[string]any `json:"inputSchema"`
}

func objectSchema(props map[string]any, required ...string) map[string]any {
	s := map[string]any{
		"type":                 "object",
		"properties":           props,
		"additionalProperties": false,
	}
	if len(required) > 0 {
		s["required"] = required
	}
	return s
}

func strProp(desc string) map[string]any {
	return map[string]any{"type": "string", "description": desc}
}

func intProp(desc string) map[string]any {
	return map[string]any{"type": "integer", "description": desc}
}

func enumProp(desc string, vals ...string) map[string]any {
	return map[string]any{"type": "string", "description": desc, "enum": vals}
}

var printerProp = strProp("CUPS queue name. Omit to use the CUPS default printer.")

func toolList() []toolDef {
	return []toolDef{
		{
			Name: "list_printers",
			Description: "List every CUPS printer with its state (idle/processing/stopped), " +
				"whether it is accepting jobs, how many jobs are queued, and which queue is the default.",
			InputSchema: objectSchema(map[string]any{}),
		},
		{
			Name: "get_printer_status",
			Description: "Detailed status for one printer (default: the CUPS default): state, state message, " +
				"state reasons, accepting-jobs flag, queued job count, make/model, device URI, default media, " +
				"duplex/colour capabilities and the ink levels the printer actually reports over IPP.",
			InputSchema: objectSchema(map[string]any{"printer": printerProp}),
		},
		{
			Name: "list_jobs",
			Description: "List print jobs with id, name, owner, state, size and creation time. " +
				"Defaults to the active queue of the default printer.",
			InputSchema: objectSchema(map[string]any{
				"printer": strProp("Printer name, or \"all\" for every queue. Omit for the default printer."),
				"which":   enumProp("Which jobs to return (default not-completed).", "not-completed", "completed", "all"),
				"limit":   intProp("Maximum number of jobs (default 50)."),
			}),
		},
		{
			Name: "print_file",
			Description: "Submit a local file to a printer via IPP, with optional copies, duplex, colour mode and media size. " +
				"Set dry_run=true to validate the job with CUPS without printing anything.",
			InputSchema: objectSchema(map[string]any{
				"path":       strProp("Absolute path (or ~/...) of the file to print."),
				"printer":    printerProp,
				"copies":     intProp("Number of copies, 1-9999 (default 1)."),
				"duplex":     enumProp("Duplex mode (defaults to the printer setting).", "one-sided", "two-sided-long-edge", "two-sided-short-edge"),
				"color_mode": enumProp("Colour or monochrome (defaults to colour).", "color", "monochrome"),
				"media":      strProp("Media size: an IPP keyword such as iso_a4_210x297mm, or a name such as A4, Letter, 4x6."),
				"job_name":   strProp("Job title shown in the queue (default: the file name)."),
				"dry_run":    map[string]any{"type": "boolean", "description": "Validate only; do not print."},
			}, "path"),
		},
		{
			Name:        "cancel_job",
			Description: "Cancel a queued print job by id (8, \"Canon-TS6360a-8\" or a job URI).",
			InputSchema: objectSchema(map[string]any{
				"job_id":  map[string]any{"type": "string", "description": "Job id as shown by list_jobs."},
				"printer": printerProp,
			}, "job_id"),
		},
		{
			Name:        "pause_printer",
			Description: "Pause a printer: it stops processing its queue (jobs stay queued).",
			InputSchema: objectSchema(map[string]any{"printer": printerProp}),
		},
		{
			Name:        "resume_printer",
			Description: "Resume a paused printer so it processes its queue again.",
			InputSchema: objectSchema(map[string]any{"printer": printerProp}),
		},
		{
			Name:        "accept_jobs",
			Description: "Make a printer accept new jobs again (the queue's accepting state).",
			InputSchema: objectSchema(map[string]any{"printer": printerProp}),
		},
		{
			Name:        "reject_jobs",
			Description: "Make a printer stop accepting new jobs; queued jobs are kept.",
			InputSchema: objectSchema(map[string]any{"printer": printerProp}),
		},
	}
}

// toolResult is the content returned from a tools/call.
type toolResult struct {
	text string
	data any
	err  bool
}

func runTool(c *Client, name string, args map[string]any) toolResult {
	switch name {
	case "list_printers":
		return listPrintersTool(c)
	case "get_printer_status":
		return printerStatusTool(c, args)
	case "list_jobs":
		return listJobsTool(c, args)
	case "print_file":
		return printFileTool(c, args)
	case "cancel_job":
		ref := argString(args, "job_id")
		out, err := c.CancelJob(ref, argString(args, "printer"))
		if err != nil {
			return toolResult{err: true, text: "Error: " + err.Error()}
		}
		return toolResult{data: out, text: fmt.Sprintf("Cancelled job %v on %v.", out["job_id"], out["printer"])}
	case "pause_printer", "resume_printer", "accept_jobs", "reject_jobs":
		action := map[string]string{
			"pause_printer": "pause", "resume_printer": "resume",
			"accept_jobs": "accept", "reject_jobs": "reject",
		}[name]
		out, err := c.SetPrinterState(argString(args, "printer"), action)
		if err != nil {
			return toolResult{err: true, text: "Error: " + err.Error()}
		}
		return toolResult{data: out, text: fmt.Sprintf("Printer %v is now %v.", out["printer"], out["action"])}
	}
	return toolResult{err: true, text: "Error: unknown tool " + name}
}

func listPrintersTool(c *Client) toolResult {
	printers, def, err := c.ListPrinters()
	if err != nil {
		return toolResult{err: true, text: "Error: " + err.Error()}
	}
	if len(printers) == 0 {
		return toolResult{
			data: map[string]any{"printers": printers, "default_printer": def},
			text: "No printers are configured in CUPS.",
		}
	}
	var b strings.Builder
	fmt.Fprintf(&b, "%d printer(s) in CUPS", len(printers))
	if def != "" {
		fmt.Fprintf(&b, "; default: %s", def)
	} else {
		b.WriteString("; no default printer set")
	}
	b.WriteString("\n")
	for _, p := range printers {
		mark := " "
		if p.IsDefault {
			mark = "*"
		}
		fmt.Fprintf(&b, "%s %-24s %-10s accepting=%s queued=%d", mark, p.Name, p.State, yesNo(p.AcceptingJobs), p.QueuedJobs)
		if p.MakeModel != "" {
			fmt.Fprintf(&b, "  (%s)", p.MakeModel)
		}
		if len(p.StateReasons) > 0 && !(len(p.StateReasons) == 1 && p.StateReasons[0] == "none") {
			fmt.Fprintf(&b, "  reasons=%s", strings.Join(p.StateReasons, ","))
		}
		if p.StateMessage != "" {
			fmt.Fprintf(&b, "  message=%q", p.StateMessage)
		}
		b.WriteString("\n")
	}
	return toolResult{
		data: map[string]any{"printers": printers, "default_printer": def},
		text: strings.TrimRight(b.String(), "\n"),
	}
}

func printerStatusTool(c *Client, args map[string]any) toolResult {
	name, err := c.ResolvePrinter(argString(args, "printer"))
	if err != nil {
		return toolResult{err: true, text: "Error: " + err.Error()}
	}
	d, err := c.PrinterStatus(name)
	if err != nil {
		return toolResult{err: true, text: "Error: " + err.Error()}
	}
	var b strings.Builder
	fmt.Fprintf(&b, "Printer: %s%s\n", d.Name, defaultSuffix(d.IsDefault))
	fmt.Fprintf(&b, "State: %s", d.State)
	if len(d.StateReasons) > 0 {
		fmt.Fprintf(&b, " (%s)", strings.Join(d.StateReasons, ", "))
	}
	b.WriteString("\n")
	if d.StateMessage != "" {
		fmt.Fprintf(&b, "State message: %s\n", d.StateMessage)
	}
	fmt.Fprintf(&b, "Accepting jobs: %s\n", yesNo(d.AcceptingJobs))
	fmt.Fprintf(&b, "Queued jobs: %d\n", d.QueuedJobs)
	if d.MakeModel != "" {
		fmt.Fprintf(&b, "Model: %s\n", d.MakeModel)
	}
	if d.DeviceURI != "" {
		fmt.Fprintf(&b, "Device: %s\n", d.DeviceURI)
	}
	if d.DefaultMedia != "" {
		fmt.Fprintf(&b, "Default media: %s\n", d.DefaultMedia)
	}
	if len(d.DuplexSupported) > 0 {
		fmt.Fprintf(&b, "Duplex: %s\n", strings.Join(d.DuplexSupported, ", "))
	}
	if len(d.ColorModes) > 0 {
		fmt.Fprintf(&b, "Colour modes: %s\n", strings.Join(d.ColorModes, ", "))
	}
	if d.CopiesMax > 0 {
		fmt.Fprintf(&b, "Copies: up to %d\n", d.CopiesMax)
	}
	if d.StateChangeTime != "" {
		fmt.Fprintf(&b, "State changed: %s\n", d.StateChangeTime)
	}
	if len(d.Supplies) == 0 {
		fmt.Fprintf(&b, "Supplies: none reported (%s)\n", d.SuppliesNote)
	} else {
		b.WriteString("Supplies (as reported by the printer over IPP):\n")
		for _, s := range d.Supplies {
			line := "  - " + s.Name
			if s.Color != "" {
				line += " " + s.Color
			}
			if s.Level != nil {
				line += fmt.Sprintf(": %d%%", *s.Level)
				if s.LowLevel != nil && *s.Level <= *s.LowLevel {
					line += " (low)"
				}
			} else {
				line += ": level not reported"
			}
			if s.Type != "" {
				line += " [" + s.Type + "]"
			}
			b.WriteString(line + "\n")
		}
	}
	return toolResult{data: d, text: strings.TrimRight(b.String(), "\n")}
}

func listJobsTool(c *Client, args map[string]any) toolResult {
	printer := strings.TrimSpace(argString(args, "printer"))
	which := argStringDefault(args, "which", "not-completed")
	limit := argIntDefault(args, "limit", 50)
	scope := printer
	var jobs []Job
	if printer == "all" || printer == "*" {
		// Get-Jobs needs a printer-uri, so query each queue and merge.
		scope = "all printers"
		printers, _, err := c.ListPrinters()
		if err != nil {
			return toolResult{err: true, text: "Error: " + err.Error()}
		}
		for _, p := range printers {
			more, err := c.ListJobs(p.Name, which, limit)
			if err != nil {
				return toolResult{err: true, text: "Error: " + err.Error()}
			}
			jobs = append(jobs, more...)
			if len(jobs) >= limit {
				break
			}
		}
	} else {
		if printer == "" {
			name, err := c.ResolvePrinter("")
			if err != nil {
				return toolResult{err: true, text: "Error: " + err.Error()}
			}
			printer, scope = name, name
		}
		var err error
		jobs, err = c.ListJobs(printer, which, limit)
		if err != nil {
			return toolResult{err: true, text: "Error: " + err.Error()}
		}
	}
	if len(jobs) > limit {
		jobs = jobs[:limit]
	}
	var b strings.Builder
	fmt.Fprintf(&b, "%d %s job(s) queued on %s\n", len(jobs), which, scope)
	for _, j := range jobs {
		fmt.Fprintf(&b, "  %-5d %-18s %-12s %-18s", j.ID, truncate(j.State, 18), truncate(j.User, 12), truncate(j.Name, 34))
		if j.SizeBytes != nil {
			fmt.Fprintf(&b, " %s", humanBytes(*j.SizeBytes))
		}
		if j.Created != "" {
			fmt.Fprintf(&b, " %s", j.Created)
		}
		if len(j.Reasons) > 0 && !(len(j.Reasons) == 1 && j.Reasons[0] == "none") {
			fmt.Fprintf(&b, " [%s]", strings.Join(j.Reasons, ","))
		}
		b.WriteString("\n")
	}
	if len(jobs) == 0 {
		b.WriteString("  (queue is empty)\n")
	}
	return toolResult{
		data: map[string]any{"printer": scope, "which": which, "jobs": jobs},
		text: strings.TrimRight(b.String(), "\n"),
	}
}

func printFileTool(c *Client, args map[string]any) toolResult {
	res, err := c.PrintFile(PrintOptions{
		Path:      argString(args, "path"),
		Printer:   argString(args, "printer"),
		Copies:    argIntDefault(args, "copies", 0),
		Duplex:    argString(args, "duplex"),
		ColorMode: argString(args, "color_mode"),
		Media:     argString(args, "media"),
		JobName:   argString(args, "job_name"),
		DryRun:    argBool(args, "dry_run", false),
	})
	if err != nil {
		return toolResult{err: true, text: "Error: " + err.Error()}
	}
	var b strings.Builder
	if res.ValidatedOnly {
		fmt.Fprintf(&b, "Job validated with CUPS (nothing printed): %s -> %s, %d copies", res.Document, res.Printer, res.Copies)
	} else {
		fmt.Fprintf(&b, "Submitted %s to %s", res.Document, res.Printer)
		if res.JobID > 0 {
			fmt.Fprintf(&b, " as job %d", res.JobID)
		}
		fmt.Fprintf(&b, " (%d copies)", res.Copies)
	}
	if res.Duplex != "" {
		fmt.Fprintf(&b, ", duplex=%s", res.Duplex)
	}
	if res.ColorMode != "" {
		fmt.Fprintf(&b, ", colour=%s", res.ColorMode)
	}
	if res.Media != "" {
		fmt.Fprintf(&b, ", media=%s", res.Media)
	}
	if res.JobState != "" {
		fmt.Fprintf(&b, ", state=%s", res.JobState)
	}
	b.WriteString(".")
	// A queued job is fine, but say so when the queue is not going to move.
	if !res.ValidatedOnly {
		if d, derr := c.PrinterStatus(res.Printer); derr == nil {
			if d.State != "idle" || hasReason(d.StateReasons, "offline-report") {
				fmt.Fprintf(&b, "\nNote: %s is %s (%s); the job will wait in the queue.",
					d.Name, d.State, strings.Join(d.StateReasons, ", "))
			}
		}
	}
	return toolResult{data: res, text: b.String()}
}

// ---------------------------------------------------------------- args

func argString(args map[string]any, key string) string {
	v, ok := args[key]
	if !ok || v == nil {
		return ""
	}
	if s, ok := v.(string); ok {
		return s
	}
	switch t := v.(type) {
	case json.Number:
		return t.String()
	case float64:
		return fmt.Sprint(t)
	}
	return ""
}

func argStringDefault(args map[string]any, key, def string) string {
	if s := argString(args, key); s != "" {
		return s
	}
	return def
}

func argIntDefault(args map[string]any, key string, def int) int {
	v, ok := args[key]
	if !ok || v == nil {
		return def
	}
	switch t := v.(type) {
	case json.Number:
		if n, err := t.Int64(); err == nil {
			return int(n)
		}
	case float64:
		return int(t)
	case string:
		var n int
		if _, err := fmt.Sscanf(t, "%d", &n); err == nil {
			return n
		}
	}
	return def
}

func argBool(args map[string]any, key string, def bool) bool {
	v, ok := args[key]
	if !ok || v == nil {
		return def
	}
	if b, ok := v.(bool); ok {
		return b
	}
	return def
}

// ---------------------------------------------------------------- text

func yesNo(b bool) string {
	if b {
		return "yes"
	}
	return "no"
}

func defaultSuffix(isDefault bool) string {
	if isDefault {
		return "  (default)"
	}
	return ""
}

func truncate(s string, n int) string {
	r := []rune(s)
	if len(r) <= n {
		return s
	}
	if n <= 1 {
		return string(r[:n])
	}
	return string(r[:n-1]) + "…"
}

func hasReason(reasons []string, want string) bool {
	for _, r := range reasons {
		if strings.EqualFold(r, want) {
			return true
		}
	}
	return false
}

func humanBytes(n int64) string {
	const unit = 1024
	if n < unit {
		return fmt.Sprintf("%dB", n)
	}
	div, exp := int64(unit), 0
	for v := n / unit; v >= unit; v /= unit {
		div *= unit
		exp++
	}
	return fmt.Sprintf("%.1f%cB", float64(n)/float64(div), "KMGT"[exp])
}
