package main

// Printer and job operations on top of the IPP client.

import (
	"errors"
	"fmt"
	"io"
	"mime"
	"os"
	"os/user"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
)

// Printer is the friendly view of a CUPS queue.
type Printer struct {
	Name          string   `json:"name"`
	State         string   `json:"state"`
	StateMessage  string   `json:"state_message,omitempty"`
	StateReasons  []string `json:"state_reasons,omitempty"`
	AcceptingJobs bool     `json:"accepting_jobs"`
	QueuedJobs    int64    `json:"queued_jobs"`
	IsDefault     bool     `json:"is_default"`
	MakeModel     string   `json:"make_and_model,omitempty"`
	DeviceURI     string   `json:"device_uri,omitempty"`
	Location      string   `json:"location,omitempty"`
	Info          string   `json:"info,omitempty"`
	Shared        bool     `json:"shared,omitempty"`
}

// Supply is one ink tank / toner cartridge as reported by IPP.
type Supply struct {
	Name      string `json:"name"`
	Type      string `json:"type,omitempty"`
	Color     string `json:"color,omitempty"`
	Level     *int64 `json:"level_percent,omitempty"`
	LowLevel  *int64 `json:"low_level_percent,omitempty"`
	HighLevel *int64 `json:"high_level_percent,omitempty"`
	Source    string `json:"source"`
}

// PrinterDetail is everything get_printer_status returns.
type PrinterDetail struct {
	Printer
	StateChangeTime string   `json:"state_change_time,omitempty"`
	UUID            string   `json:"uuid,omitempty"`
	DefaultMedia    string   `json:"default_media,omitempty"`
	MediaSupported  []string `json:"media_supported,omitempty"`
	ColorSupported  bool     `json:"color_supported"`
	DuplexSupported []string `json:"sides_supported,omitempty"`
	ColorModes      []string `json:"print_color_modes_supported,omitempty"`
	CopiesMax       int64    `json:"copies_max,omitempty"`
	DocumentFormats []string `json:"document_formats_supported,omitempty"`
	Supplies        []Supply `json:"supplies"`
	SuppliesNote    string   `json:"supplies_note,omitempty"`
}

// Job is the friendly view of a print job.
type Job struct {
	ID        int64    `json:"id"`
	Name      string   `json:"name"`
	User      string   `json:"user,omitempty"`
	State     string   `json:"state"`
	Reasons   []string `json:"state_reasons,omitempty"`
	SizeBytes *int64   `json:"size_bytes,omitempty"`
	Created   string   `json:"created,omitempty"`
	Printer   string   `json:"printer,omitempty"`
	URI       string   `json:"uri,omitempty"`
}

// printerAttrs are the attributes requested for status and listing.
var printerAttrs = []string{
	"printer-name", "printer-uri-supported", "printer-state",
	"printer-state-message", "printer-state-reasons", "printer-state-change-time",
	"printer-is-accepting-jobs", "printer-is-shared", "queued-job-count",
	"printer-make-and-model", "device-uri", "printer-location", "printer-info",
	"printer-uuid", "media-default", "media-supported",
	"color-supported", "sides-supported", "print-color-mode-supported",
	"copies-supported", "document-format-supported",
	"marker-names", "marker-levels", "marker-colors", "marker-types",
	"marker-low-levels", "marker-high-levels",
	"printer-supply", "printer-supply-description",
}

// ListPrinters returns every queue known to CUPS plus which one is default.
func (c *Client) ListPrinters() ([]Printer, string, error) {
	def, _ := c.DefaultPrinter()

	var printers []Printer
	var resp *Message
	resp, err := c.do(opCUPSGetPrinters, func(w *writer) {
		w.multi(tagKeyword, "requested-attributes", printerAttrs)
	}, nil, 0)
	if err == nil {
		for _, attrs := range resp.GroupAttrs(tagPrinter) {
			p := printerFrom(attrs)
			if p.Name == "" {
				continue
			}
			p.IsDefault = strings.EqualFold(p.Name, def)
			printers = append(printers, p)
		}
	} else {
		// CUPS-Get-Printers can be refused; Get-Printer-Attributes per
		// queue is not, so fall back to a direct query for the default.
		if def == "" {
			return nil, "", err
		}
		p, derr := c.PrinterStatus(def)
		if derr != nil {
			return nil, "", err
		}
		p.IsDefault = true
		printers = append(printers, p.Printer)
	}
	sort.Slice(printers, func(i, j int) bool { return printers[i].Name < printers[j].Name })
	return printers, def, nil
}

// DefaultPrinter returns the CUPS default destination ("" when unset).
func (c *Client) DefaultPrinter() (string, error) {
	resp, err := c.do(opCUPSGetDefault, func(w *writer) {
		w.multi(tagKeyword, "requested-attributes", []string{"printer-name"})
	}, nil, 0)
	if err != nil {
		if IsNotFound(err) {
			return "", nil
		}
		return "", err
	}
	if a, ok := resp.Find("printer-name", tagPrinter); ok {
		return a.Text(), nil
	}
	return "", nil
}

// ResolvePrinter returns the requested printer name, or the default one.
func (c *Client) ResolvePrinter(name string) (string, error) {
	name = strings.TrimSpace(name)
	if name != "" {
		return name, nil
	}
	def, err := c.DefaultPrinter()
	if err != nil {
		return "", err
	}
	if def == "" {
		return "", errors.New("no printer given and CUPS has no default printer (set one with lpadmin -d <printer>)")
	}
	return def, nil
}

// PrinterStatus fetches the full attribute set for one queue.
func (c *Client) PrinterStatus(name string) (*PrinterDetail, error) {
	name = strings.TrimSpace(name)
	if name == "" {
		return nil, errors.New("printer name is empty")
	}
	attrs, err := c.printerAttributes(name)
	if err != nil {
		if IsNotFound(err) {
			return nil, fmt.Errorf("printer %q is not configured in CUPS (try list_printers)", name)
		}
		return nil, err
	}
	p := printerFrom(attrs)
	p.Name = firstNonEmpty(p.Name, name)
	def, _ := c.DefaultPrinter()
	p.IsDefault = strings.EqualFold(p.Name, def)

	d := &PrinterDetail{Printer: p}
	if a, ok := findAttr(attrs, "printer-state-change-time"); ok {
		d.StateChangeTime = unixTime(a.Int())
	}
	if a, ok := findAttr(attrs, "printer-uuid"); ok {
		d.UUID = a.Text()
	}
	if a, ok := findAttr(attrs, "media-default"); ok {
		d.DefaultMedia = a.Text()
	}
	if a, ok := findAttr(attrs, "media-supported"); ok {
		d.MediaSupported = a.Strings()
	}
	if a, ok := findAttr(attrs, "color-supported"); ok {
		d.ColorSupported = a.Bool()
	}
	if a, ok := findAttr(attrs, "sides-supported"); ok {
		d.DuplexSupported = a.Strings()
	}
	if a, ok := findAttr(attrs, "print-color-mode-supported"); ok {
		d.ColorModes = a.Strings()
	}
	if a, ok := findAttr(attrs, "copies-supported"); ok {
		if s := fmt.Sprint(valueText(a)); strings.Contains(s, "-") {
			parts := strings.SplitN(s, "-", 2)
			if n, err := strconv.ParseInt(parts[1], 10, 64); err == nil {
				d.CopiesMax = n
			}
		}
	}
	if a, ok := findAttr(attrs, "document-format-supported"); ok {
		d.DocumentFormats = a.Strings()
	}
	d.Supplies, d.SuppliesNote = suppliesFrom(attrs)
	return d, nil
}

func (c *Client) printerAttributes(name string) ([]Attr, error) {
	resp, err := c.do(opGetPrinterAttributes, func(w *writer) {
		w.attr(tagURI, "printer-uri", []byte("ipp://localhost/printers/"+name))
		w.multi(tagKeyword, "requested-attributes", printerAttrs)
	}, nil, 0)
	if err != nil {
		return nil, err
	}
	for _, attrs := range resp.GroupAttrs(tagPrinter) {
		return attrs, nil
	}
	return nil, fmt.Errorf("CUPS returned no attributes for printer %q", name)
}

func printerFrom(attrs []Attr) Printer {
	var p Printer
	if a, ok := findAttr(attrs, "printer-name"); ok {
		p.Name = a.Text()
	}
	if a, ok := findAttr(attrs, "printer-state"); ok {
		p.State = printerStateName(a.Int())
	}
	if a, ok := findAttr(attrs, "printer-state-message"); ok {
		p.StateMessage = a.Text()
	}
	if a, ok := findAttr(attrs, "printer-state-reasons"); ok {
		p.StateReasons = cleanReasons(a.Strings())
	}
	if a, ok := findAttr(attrs, "printer-is-accepting-jobs"); ok {
		p.AcceptingJobs = a.Bool()
	}
	if a, ok := findAttr(attrs, "queued-job-count"); ok {
		p.QueuedJobs = a.Int()
	}
	if a, ok := findAttr(attrs, "printer-make-and-model"); ok {
		p.MakeModel = a.Text()
	}
	if a, ok := findAttr(attrs, "device-uri"); ok {
		p.DeviceURI = a.Text()
	}
	if a, ok := findAttr(attrs, "printer-location"); ok {
		p.Location = a.Text()
	}
	if a, ok := findAttr(attrs, "printer-info"); ok {
		p.Info = a.Text()
	}
	if a, ok := findAttr(attrs, "printer-is-shared"); ok {
		p.Shared = a.Bool()
	}
	return p
}

// suppliesFrom maps the IPP marker attributes to readable ink levels.
// Only levels the printer actually reports are returned.
func suppliesFrom(attrs []Attr) ([]Supply, string) {
	names, okNames := findAttr(attrs, "marker-names")
	levels, okLevels := findAttr(attrs, "marker-levels")
	if !okLevels {
		if supp, ok := findAttr(attrs, "printer-supply"); ok {
			return parsePrinterSupply(supp.Strings())
		}
		return []Supply{}, "the printer reports no marker-levels or printer-supply attributes"
	}
	var colors, types, lows, highs []string
	if a, ok := findAttr(attrs, "marker-colors"); ok {
		colors = a.Strings()
	}
	if a, ok := findAttr(attrs, "marker-types"); ok {
		types = a.Strings()
	}
	if a, ok := findAttr(attrs, "marker-low-levels"); ok {
		lows = a.Strings()
	}
	if a, ok := findAttr(attrs, "marker-high-levels"); ok {
		highs = a.Strings()
	}
	levelList := levels.Ints()
	nameList := []string(nil)
	if okNames {
		nameList = names.Strings()
	}
	descs := []string(nil)
	if a, ok := findAttr(attrs, "printer-supply-description"); ok {
		descs = a.Strings()
	}

	var out []Supply
	for i, lvl := range levelList {
		s := Supply{Source: "IPP marker-levels"}
		if i < len(nameList) {
			s.Name = nameList[i]
		}
		if s.Name == "" && i < len(descs) {
			s.Name = descs[i]
		}
		if s.Name == "" {
			s.Name = fmt.Sprintf("supply %d", i+1)
		}
		if i < len(colors) {
			s.Color = colors[i]
		}
		if i < len(types) {
			s.Type = types[i]
		}
		l := lvl
		s.Level = &l
		if i < len(lows) {
			if n, err := strconv.ParseInt(lows[i], 10, 64); err == nil {
				s.LowLevel = &n
			}
		}
		if i < len(highs) {
			if n, err := strconv.ParseInt(highs[i], 10, 64); err == nil {
				s.HighLevel = &n
			}
		}
		out = append(out, s)
	}
	note := ""
	if len(out) == 0 {
		note = "the printer returned an empty marker-levels attribute"
	}
	return out, note
}

// parsePrinterSupply understands the modern printer-supply octet strings
// ("index=1;type=inkCartridge;unit=percent;maxcapacity=100;level=40;...").
func parsePrinterSupply(values []string) ([]Supply, string) {
	var out []Supply
	for _, v := range values {
		s := Supply{Source: "IPP printer-supply"}
		for _, field := range strings.Split(strings.TrimSuffix(v, ";"), ";") {
			kv := strings.SplitN(field, "=", 2)
			if len(kv) != 2 {
				continue
			}
			key, val := strings.TrimSpace(kv[0]), strings.TrimSpace(kv[1])
			switch key {
			case "type":
				s.Type = val
			case "colorantname", "name":
				if s.Name == "" {
					s.Name = val
				}
			case "level":
				if n, err := strconv.ParseInt(val, 10, 64); err == nil {
					s.Level = &n
				}
			case "maxcapacity":
				if n, err := strconv.ParseInt(val, 10, 64); err == nil && s.HighLevel == nil && n == 100 {
					s.HighLevel = &n
				}
			}
		}
		if s.Name == "" {
			s.Name = fmt.Sprintf("supply %d", len(out)+1)
		}
		out = append(out, s)
	}
	if len(out) == 0 {
		return []Supply{}, "the printer reports no supplies"
	}
	return out, ""
}

// ListJobs returns jobs for one queue (or all queues when name is empty).
func (c *Client) ListJobs(printer, which string, limit int) ([]Job, error) {
	if which == "" {
		which = "not-completed"
	}
	switch which {
	case "not-completed", "completed":
	default:
		return nil, fmt.Errorf("invalid which value %q (use not-completed, completed or all)", which)
	}
	if limit <= 0 {
		limit = 50
	}
	requested := []string{
		"job-id", "job-name", "job-originating-user-name", "job-state",
		"job-state-reasons", "job-k-octets", "job-printer-uri",
		"time-at-creation", "job-uri",
	}
	resp, err := c.do(opGetJobs, func(w *writer) {
		if printer != "" {
			w.attr(tagURI, "printer-uri", []byte("ipp://localhost/printers/"+printer))
		}
		if which != "all" {
			w.attr(tagKeyword, "which-jobs", []byte(which))
		}
		w.boolean("my-jobs", false)
		w.integer("limit", int32(limit))
		w.multi(tagKeyword, "requested-attributes", requested)
	}, nil, 0)
	if err != nil {
		if IsNotFound(err) {
			return nil, fmt.Errorf("printer %q is not configured in CUPS", printer)
		}
		return nil, err
	}
	var jobs []Job
	for _, attrs := range resp.GroupAttrs(tagJob) {
		j := Job{State: "unknown"}
		if a, ok := findAttr(attrs, "job-id"); ok {
			j.ID = a.Int()
		}
		if a, ok := findAttr(attrs, "job-name"); ok {
			j.Name = a.Text()
		}
		if a, ok := findAttr(attrs, "job-originating-user-name"); ok {
			j.User = a.Text()
		}
		if a, ok := findAttr(attrs, "job-state"); ok {
			j.State = jobStateName(a.Int())
		}
		if a, ok := findAttr(attrs, "job-state-reasons"); ok {
			j.Reasons = cleanReasons(a.Strings())
		}
		if a, ok := findAttr(attrs, "job-k-octets"); ok {
			n := a.Int() * 1024
			j.SizeBytes = &n
		}
		if a, ok := findAttr(attrs, "time-at-creation"); ok {
			j.Created = unixTime(a.Int())
		}
		if a, ok := findAttr(attrs, "job-printer-uri"); ok {
			j.Printer = printerFromURI(a.Text())
		}
		if a, ok := findAttr(attrs, "job-uri"); ok {
			j.URI = a.Text()
		}
		jobs = append(jobs, j)
	}
	return jobs, nil
}

// PrintOptions is the input for print_file.
type PrintOptions struct {
	Path      string
	Printer   string
	Copies    int
	Duplex    string
	ColorMode string
	Media     string
	JobName   string
	DryRun    bool
}

// PrintResult describes the submitted (or validated) job.
type PrintResult struct {
	JobID         int64  `json:"job_id,omitempty"`
	JobURI        string `json:"job_uri,omitempty"`
	JobState      string `json:"job_state,omitempty"`
	JobName       string `json:"job_name,omitempty"`
	Printer       string `json:"printer"`
	Document      string `json:"document"`
	Format        string `json:"document_format"`
	SizeBytes     int64  `json:"size_bytes"`
	Copies        int    `json:"copies"`
	Duplex        string `json:"duplex,omitempty"`
	ColorMode     string `json:"color_mode,omitempty"`
	Media         string `json:"media,omitempty"`
	ValidatedOnly bool   `json:"validated_only"`
}

// PrintFile validates or submits a local file.
func (c *Client) PrintFile(opts PrintOptions) (*PrintResult, error) {
	printer, err := c.ResolvePrinter(opts.Printer)
	if err != nil {
		return nil, err
	}
	path := strings.TrimSpace(opts.Path)
	if path == "" {
		return nil, errors.New("path is required")
	}
	if strings.HasPrefix(path, "~/") {
		if home, herr := os.UserHomeDir(); herr == nil {
			path = filepath.Join(home, path[2:])
		}
	}
	abs, err := filepath.Abs(path)
	if err != nil {
		return nil, fmt.Errorf("bad path %q: %v", path, err)
	}
	st, err := os.Stat(abs)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, fmt.Errorf("file not found: %s", abs)
		}
		return nil, fmt.Errorf("cannot read %s: %v", abs, err)
	}
	if st.IsDir() {
		return nil, fmt.Errorf("%s is a directory; print_file needs a single file", abs)
	}
	if st.Size() == 0 {
		return nil, fmt.Errorf("%s is empty", abs)
	}
	f, err := os.Open(abs)
	if err != nil {
		return nil, fmt.Errorf("cannot open %s: %v", abs, err)
	}
	defer f.Close()

	copies := opts.Copies
	if copies == 0 {
		copies = 1
	}
	if copies < 1 || copies > 9999 {
		return nil, fmt.Errorf("copies must be between 1 and 9999 (got %d)", copies)
	}

	sides, err := normalizeDuplex(opts.Duplex)
	if err != nil {
		return nil, err
	}
	colorMode, err := normalizeColorMode(opts.ColorMode)
	if err != nil {
		return nil, err
	}
	media, err := normalizeMedia(opts.Media)
	if err != nil {
		return nil, err
	}
	jobName := strings.TrimSpace(opts.JobName)
	if jobName == "" {
		jobName = filepath.Base(abs)
	}
	format := documentFormat(abs)

	op := uint16(opPrintJob)
	if opts.DryRun {
		op = opValidateJob
	}

	resp, err := c.do(op, func(w *writer) {
		w.attr(tagURI, "printer-uri", []byte("ipp://localhost/printers/"+printer))
		w.attr(tagNameWithoutLang, "requesting-user-name", []byte(currentUser()))
		w.attr(tagNameWithoutLang, "job-name", []byte(jobName))
		w.attr(tagMIMEType, "document-format", []byte(format))
		w.integer("copies", int32(copies))
		if sides != "" {
			w.attr(tagKeyword, "sides", []byte(sides))
		}
		if colorMode != "" {
			w.attr(tagKeyword, "print-color-mode", []byte(colorMode))
		}
		if media != "" {
			w.attr(tagKeyword, "media", []byte(media))
		}
	}, ifReader(opts.DryRun, f), fileSize(opts.DryRun, st))
	if err != nil {
		if IsNotFound(err) {
			return nil, fmt.Errorf("printer %q is not configured in CUPS", printer)
		}
		var ie *IPPError
		if errors.As(err, &ie) && ie.Status == 0x0506 {
			return nil, fmt.Errorf("printer %q is rejecting jobs (use resume_printer or accept_jobs)", printer)
		}
		return nil, fmt.Errorf("CUPS refused the job for %q: %v", printer, err)
	}
	res := &PrintResult{
		Printer:       printer,
		Document:      abs,
		Format:        format,
		SizeBytes:     st.Size(),
		Copies:        copies,
		Duplex:        sides,
		ColorMode:     colorMode,
		Media:         media,
		JobName:       jobName,
		ValidatedOnly: opts.DryRun,
	}
	if a, ok := resp.Find("job-id", tagJob); ok {
		res.JobID = a.Int()
	}
	if a, ok := resp.Find("job-uri", tagJob); ok {
		res.JobURI = a.Text()
	}
	if a, ok := resp.Find("job-state", tagJob); ok {
		res.JobState = jobStateName(a.Int())
	}
	return res, nil
}

func ifReader(dry bool, f *os.File) io.Reader {
	if dry {
		return nil
	}
	return f
}

func fileSize(dry bool, st os.FileInfo) int64 {
	if dry {
		return 0
	}
	return st.Size()
}

// CancelJob cancels one job by numeric id, "Printer-N" or job URI.
func (c *Client) CancelJob(jobRef, printer string) (map[string]any, error) {
	printer, id, err := splitJobRef(jobRef, printer)
	if err != nil {
		return nil, err
	}
	if printer == "" {
		if printer, err = c.ResolvePrinter(""); err != nil {
			return nil, err
		}
	}
	_, err = c.do(opCancelJob, func(w *writer) {
		w.attr(tagURI, "printer-uri", []byte("ipp://localhost/printers/"+printer))
		w.integer("job-id", int32(id))
		w.attr(tagNameWithoutLang, "requesting-user-name", []byte(currentUser()))
	}, nil, 0)
	if err != nil {
		if IsNotFound(err) {
			return nil, fmt.Errorf("no job %d on printer %q (it may have finished; try list_jobs)", id, printer)
		}
		return nil, fmt.Errorf("could not cancel job %d: %v", id, err)
	}
	return map[string]any{"cancelled": true, "job_id": id, "printer": printer}, nil
}

// SetPrinterState performs pause/resume and accept/reject operations.
func (c *Client) SetPrinterState(printer, action string) (map[string]any, error) {
	printer, err := c.ResolvePrinter(printer)
	if err != nil {
		return nil, err
	}
	var op uint16
	var text string
	switch action {
	case "pause":
		op, text = opPausePrinter, "paused"
	case "resume":
		op, text = opResumePrinter, "resumed"
	case "accept":
		op, text = opCUPSAcceptJobs, "accepting jobs"
	case "reject":
		op, text = opCUPSRejectJobs, "rejecting jobs"
	default:
		return nil, fmt.Errorf("unknown action %q", action)
	}
	_, err = c.do(op, func(w *writer) {
		w.attr(tagURI, "printer-uri", []byte("ipp://localhost/printers/"+printer))
		w.attr(tagNameWithoutLang, "requesting-user-name", []byte(currentUser()))
	}, nil, 0)
	if err != nil {
		if IsNotFound(err) {
			return nil, fmt.Errorf("printer %q is not configured in CUPS", printer)
		}
		if action == "pause" || action == "resume" || action == "accept" || action == "reject" {
			var ie *IPPError
			if errors.As(err, &ie) && (ie.Status == 0x0401 || ie.Status == 0x0403) {
				return nil, fmt.Errorf("CUPS refused to change %q: %v (this usually needs to run as a CUPS admin user)", printer, err)
			}
		}
		return nil, fmt.Errorf("could not %s printer %q: %v", action, printer, err)
	}
	d, derr := c.PrinterStatus(printer)
	out := map[string]any{"printer": printer, "action": text}
	if derr == nil {
		out["state"] = d.State
		out["accepting_jobs"] = d.AcceptingJobs
	}
	return out, nil
}

// ---------------------------------------------------------------- helpers

func findAttr(attrs []Attr, name string) (Attr, bool) {
	for _, a := range attrs {
		if strings.EqualFold(a.Name, name) {
			return a, true
		}
	}
	return Attr{}, false
}

func printerStateName(v int64) string {
	switch v {
	case 3:
		return "idle"
	case 4:
		return "processing"
	case 5:
		return "stopped"
	}
	return fmt.Sprintf("unknown(%d)", v)
}

func jobStateName(v int64) string {
	switch v {
	case 3:
		return "pending"
	case 4:
		return "pending-held"
	case 5:
		return "processing"
	case 6:
		return "processing-stopped"
	case 7:
		return "canceled"
	case 8:
		return "aborted"
	case 9:
		return "completed"
	}
	return fmt.Sprintf("unknown(%d)", v)
}

// cleanReasons drops the meaningless "none" keyword and labels it clearly.
func cleanReasons(in []string) []string {
	var out []string
	for _, r := range in {
		if r == "" || r == "none" {
			continue
		}
		out = append(out, r)
	}
	if len(out) == 0 {
		return []string{"none"}
	}
	return out
}

func currentUser() string {
	if u, err := user.Current(); err == nil && u.Username != "" {
		return u.Username
	}
	for _, k := range []string{"USER", "LOGNAME"} {
		if v := os.Getenv(k); v != "" {
			return v
		}
	}
	return "anonymous"
}

func printerFromURI(uri string) string {
	if i := strings.LastIndex(uri, "/printers/"); i >= 0 {
		return uri[i+len("/printers/"):]
	}
	return ""
}

func splitJobRef(ref, printer string) (string, int64, error) {
	ref = strings.TrimSpace(ref)
	if ref == "" {
		return "", 0, errors.New("job_id is required")
	}
	if strings.Contains(ref, "/jobs/") {
		ref = ref[strings.LastIndex(ref, "/jobs/")+len("/jobs/"):]
	}
	if n, err := strconv.ParseInt(ref, 10, 64); err == nil {
		return printer, n, nil
	}
	// "Canon-TS6360a-12" style CUPS job reference.
	i := strings.LastIndex(ref, "-")
	if i <= 0 {
		return "", 0, fmt.Errorf("cannot understand job id %q (use a number, Printer-12, or a job URI)", ref)
	}
	n, err := strconv.ParseInt(ref[i+1:], 10, 64)
	if err != nil {
		return "", 0, fmt.Errorf("cannot understand job id %q (use a number, Printer-12, or a job URI)", ref)
	}
	return firstNonEmpty(printer, ref[:i]), n, nil
}

func normalizeDuplex(s string) (string, error) {
	switch strings.ToLower(strings.TrimSpace(s)) {
	case "":
		return "", nil
	case "one-sided", "one_sided", "none", "simplex", "single", "off":
		return "one-sided", nil
	case "two-sided-long-edge", "long-edge", "long", "duplex", "flip", "book":
		return "two-sided-long-edge", nil
	case "two-sided-short-edge", "short-edge", "short", "tumble", "calendar":
		return "two-sided-short-edge", nil
	}
	return "", fmt.Errorf("invalid duplex %q (use one-sided, two-sided-long-edge or two-sided-short-edge)", s)
}

func normalizeColorMode(s string) (string, error) {
	switch strings.ToLower(strings.TrimSpace(s)) {
	case "":
		return "", nil
	case "color", "colour":
		return "color", nil
	case "monochrome", "mono", "gray", "grey", "grayscale", "greyscale", "black-and-white", "bw":
		return "monochrome", nil
	}
	return "", fmt.Errorf("invalid color_mode %q (use color or monochrome)", s)
}

var mediaAliases = map[string]string{
	"a4":                "iso_a4_210x297mm",
	"a4.borderless":     "om_a-4.borderless_210x297mm",
	"a5":                "iso_a5_148x210mm",
	"letter":            "na_letter_8.5x11in",
	"letter.borderless": "oe_letter.borderless_8.5x11in",
	"legal":             "na_legal_8.5x14in",
	"b5":                "jis_b5_182x257mm",
	"a4 borderless":     "om_a-4.borderless_210x297mm",
	"4x6":               "na_index-4x6_4x6in",
	"4x6.borderless":    "oe_4x-6.borderless_4x6in",
	"5x7":               "na_5x7_5x7in",
	"5x7.borderless":    "oe_5x-7.borderless_5x7in",
	"8x10":              "na_govt-letter_8x10in",
	"dl":                "iso_dl_110x220mm",
	"env10":             "na_number-10_4.125x9.5in",
	"postcard":          "jpn_hagaki_100x148mm",
	"5x5":               "oe_square-photo_5x5in",
	"3.5x5":             "oe_photo-l_3.5x5in",
}

func normalizeMedia(s string) (string, error) {
	s = strings.TrimSpace(s)
	if s == "" {
		return "", nil
	}
	if m, ok := mediaAliases[strings.ToLower(s)]; ok {
		return m, nil
	}
	if strings.ContainsAny(s, " \t") || strings.Contains(s, ",") {
		return "", fmt.Errorf("invalid media %q (use an IPP size keyword such as iso_a4_210x297mm, or a name like A4)", s)
	}
	return s, nil
}

func documentFormat(path string) string {
	if t := mime.TypeByExtension(strings.ToLower(filepath.Ext(path))); t != "" {
		if i := strings.Index(t, ";"); i >= 0 {
			t = t[:i]
		}
		switch t {
		case "application/pdf", "application/postscript", "image/jpeg", "image/png",
			"image/tiff", "text/plain", "text/html":
			return t
		}
	}
	return "application/octet-stream"
}

func firstNonEmpty(vals ...string) string {
	for _, v := range vals {
		if v != "" {
			return v
		}
	}
	return ""
}

func unixTime(sec int64) string {
	if sec <= 0 {
		return ""
	}
	return timeUnix(sec)
}
