package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

// ---------------------------------------------------------------------------
// CLI plumbing
// ---------------------------------------------------------------------------

// cliError carries what the CLI actually printed so tools can surface it
// verbatim instead of inventing a message.
type cliError struct {
	Args   []string
	Stdout string
	Stderr string
	Code   int
	Err    error
}

func (e *cliError) Error() string {
	detail := trimSpace(e.Stderr)
	if detail == "" {
		detail = trimSpace(e.Stdout)
	}
	if detail == "" {
		detail = e.Err.Error()
	}
	return fmt.Sprintf("`tailscale %s` failed (exit %d): %s",
		strings.Join(e.Args, " "), e.Code, detail)
}

func tailscaleBin() (string, error) {
	if p := os.Getenv("TAILSCALE_BIN"); p != "" {
		return p, nil
	}
	p, err := exec.LookPath("tailscale")
	if err != nil {
		return "", fmt.Errorf("tailscale CLI not found in PATH (install the tailscale package, or set TAILSCALE_BIN)")
	}
	return p, nil
}

// runTS executes `tailscale <args...>` with a timeout. Both streams are
// captured separately: the CLI writes progress noise (portmap/UPnP chatter,
// for instance) to stderr even on success.
func runTS(ctx context.Context, timeout time.Duration, args ...string) (string, string, error) {
	bin, err := tailscaleBin()
	if err != nil {
		return "", "", err
	}
	cctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()

	cmd := exec.CommandContext(cctx, bin, args...)
	var out, errb bytes.Buffer
	cmd.Stdout = &out
	cmd.Stderr = &errb
	cmd.Env = os.Environ()

	runErr := cmd.Run()
	if runErr == nil {
		return out.String(), errb.String(), nil
	}
	if cctx.Err() == context.DeadlineExceeded {
		return out.String(), errb.String(), fmt.Errorf("`tailscale %s` timed out after %s",
			strings.Join(args, " "), timeout)
	}
	code := -1
	if ee, ok := runErr.(*exec.ExitError); ok {
		code = ee.ExitCode()
	}
	return out.String(), errb.String(), &cliError{
		Args: args, Stdout: out.String(), Stderr: errb.String(), Code: code, Err: runErr,
	}
}

func runTSJSON(ctx context.Context, timeout time.Duration, dst any, args ...string) error {
	out, _, err := runTS(ctx, timeout, args...)
	if err != nil {
		return err
	}
	if err := json.Unmarshal([]byte(out), dst); err != nil {
		return fmt.Errorf("could not parse JSON from `tailscale %s`: %v", strings.Join(args, " "), err)
	}
	return nil
}

// ---------------------------------------------------------------------------
// `tailscale status --json`
// ---------------------------------------------------------------------------

type tsStatus struct {
	Version        string             `json:"Version"`
	BackendState   string             `json:"BackendState"`
	TUN            bool               `json:"TUN"`
	HaveNodeKey    bool               `json:"HaveNodeKey"`
	AuthURL        string             `json:"AuthURL"`
	TailscaleIPs   []string           `json:"TailscaleIPs"`
	MagicDNSSuffix string             `json:"MagicDNSSuffix"`
	Health         []string           `json:"Health"`
	CurrentTailnet *tsCurrentTailnet  `json:"CurrentTailnet"`
	Self           *tsPeer            `json:"Self"`
	Peer           map[string]*tsPeer `json:"Peer"`
	User           map[string]tsUser  `json:"User"`
}

type tsCurrentTailnet struct {
	Name            string `json:"Name"`
	StableID        string `json:"StableID"`
	MagicDNSSuffix  string `json:"MagicDNSSuffix"`
	MagicDNSEnabled bool   `json:"MagicDNSEnabled"`
	SelfDNSName     string `json:"SelfDNSName"`
}

type tsPeer struct {
	ID             string   `json:"ID"`
	PublicKey      string   `json:"PublicKey"`
	HostName       string   `json:"HostName"`
	DNSName        string   `json:"DNSName"`
	OS             string   `json:"OS"`
	UserID         int64    `json:"UserID"`
	TailscaleIPs   []string `json:"TailscaleIPs"`
	AllowedIPs     []string `json:"AllowedIPs"`
	Tags           []string `json:"Tags"`
	Relay          string   `json:"Relay"`
	CurAddr        string   `json:"CurAddr"`
	Online         bool     `json:"Online"`
	ExitNode       bool     `json:"ExitNode"`
	ExitNodeOption bool     `json:"ExitNodeOption"`
	Active         bool     `json:"Active"`
	RxBytes        int64    `json:"RxBytes"`
	TxBytes        int64    `json:"TxBytes"`
	Created        string   `json:"Created"`
	LastSeen       string   `json:"LastSeen"`
	LastHandshake  string   `json:"LastHandshake"`
	KeyExpiry      string   `json:"KeyExpiry"`
}

type tsUser struct {
	ID          int64  `json:"ID"`
	LoginName   string `json:"LoginName"`
	DisplayName string `json:"DisplayName"`
}

func fetchStatus(ctx context.Context) (*tsStatus, error) {
	var st tsStatus
	if err := runTSJSON(ctx, 15*time.Second, &st, "status", "--json"); err != nil {
		return nil, err
	}
	return &st, nil
}

// normalizeTime maps Tailscale's zero timestamps to "" so callers can say
// "never" instead of printing year 1.
func normalizeTime(s string) string {
	if s == "" || strings.HasPrefix(s, "0001-01-01") {
		return ""
	}
	return s
}

func peerUser(st *tsStatus, p *tsPeer) string {
	if p.UserID == 0 || st.User == nil {
		return ""
	}
	u, ok := st.User[strconv.FormatInt(p.UserID, 10)]
	if !ok {
		return ""
	}
	if u.DisplayName != "" {
		return u.DisplayName
	}
	return u.LoginName
}

type deviceOut struct {
	Hostname       string   `json:"hostname"`
	DNSName        string   `json:"dnsName,omitempty"`
	OS             string   `json:"os"`
	User           string   `json:"user,omitempty"`
	IPs            []string `json:"ipAddresses"`
	Online         bool     `json:"online"`
	LastSeen       string   `json:"lastSeen"`
	LastHandshake  string   `json:"lastHandshake,omitempty"`
	Relay          string   `json:"relay,omitempty"`
	DirectEndpoint string   `json:"directEndpoint,omitempty"`
	Active         bool     `json:"active,omitempty"`
	ExitNode       bool     `json:"exitNode"`
	ExitNodeOption bool     `json:"exitNodeOption"`
	Tags           []string `json:"tags,omitempty"`
	RxBytes        int64    `json:"rxBytes"`
	TxBytes        int64    `json:"txBytes"`
	Created        string   `json:"created,omitempty"`
}

func deviceFromPeer(st *tsStatus, p *tsPeer) deviceOut {
	d := deviceOut{
		Hostname:       p.HostName,
		DNSName:        strings.TrimSuffix(p.DNSName, "."),
		OS:             p.OS,
		User:           peerUser(st, p),
		IPs:            p.TailscaleIPs,
		Online:         p.Online,
		LastSeen:       normalizeTime(p.LastSeen),
		LastHandshake:  normalizeTime(p.LastHandshake),
		Relay:          p.Relay,
		DirectEndpoint: p.CurAddr,
		Active:         p.Active,
		ExitNode:       p.ExitNode,
		ExitNodeOption: p.ExitNodeOption,
		Tags:           p.Tags,
		RxBytes:        p.RxBytes,
		TxBytes:        p.TxBytes,
		Created:        p.Created,
	}
	if d.IPs == nil {
		d.IPs = []string{}
	}
	return d
}

// ---------------------------------------------------------------------------
// `tailscale dns status --json`
// ---------------------------------------------------------------------------

type tsDNSStatus struct {
	TailscaleDNS        bool                    `json:"TailscaleDNS"`
	CurrentTailnet      *tsCurrentTailnet       `json:"CurrentTailnet"`
	Resolvers           []tsResolver            `json:"Resolvers"`
	SplitDNSRoutes      map[string][]tsResolver `json:"SplitDNSRoutes"`
	SearchDomains       []string                `json:"SearchDomains"`
	CertDomains         []string                `json:"CertDomains"`
	ExitNodeFilteredSet []string                `json:"ExitNodeFilteredSet"`
	SystemDNSError      string                  `json:"SystemDNSError"`
}

type tsResolver struct {
	Addr string `json:"Addr"`
}

// ---------------------------------------------------------------------------
// netcheck
// ---------------------------------------------------------------------------

type netcheckJSON struct {
	Now                   string             `json:"Now"`
	UDP                   bool               `json:"UDP"`
	IPv4                  bool               `json:"IPv4"`
	IPv6                  bool               `json:"IPv6"`
	IPv4CanSend           bool               `json:"IPv4CanSend"`
	IPv6CanSend           bool               `json:"IPv6CanSend"`
	OSHasIPv6             bool               `json:"OSHasIPv6"`
	ICMPv4                bool               `json:"ICMPv4"`
	MappingVariesByDestIP bool               `json:"MappingVariesByDestIP"`
	UPnP                  bool               `json:"UPnP"`
	PMP                   bool               `json:"PMP"`
	PCP                   bool               `json:"PCP"`
	PreferredDERP         int                `json:"PreferredDERP"`
	RegionLatency         map[string]float64 `json:"RegionLatency"`
	GlobalV4              string             `json:"GlobalV4"`
	GlobalV6              string             `json:"GlobalV6"`
	CaptivePortal         *bool              `json:"CaptivePortal"`
}

type derpMap struct {
	Regions map[string]struct {
		RegionCode string `json:"RegionCode"`
		RegionName string `json:"RegionName"`
	} `json:"Regions"`
}

type derpLatency struct {
	Region string  `json:"region"`
	Code   string  `json:"code,omitempty"`
	Name   string  `json:"name,omitempty"`
	Ms     float64 `json:"latencyMs"`
}

type derpName struct{ Code, Name string }

// derpNames maps region IDs to codes/names using the (non-stable but
// read-only) debug DERP map. Failure is fine: names are decoration.
func derpNames(ctx context.Context) map[string]derpName {
	out := map[string]derpName{}
	var dm derpMap
	if err := runTSJSON(ctx, 10*time.Second, &dm, "debug", "derp-map"); err != nil {
		return out
	}
	for id, r := range dm.Regions {
		out[id] = derpName{r.RegionCode, r.RegionName}
	}
	return out
}

// ---------------------------------------------------------------------------
// `tailscale ping` (text output: the CLI has no --json flag for ping)
// ---------------------------------------------------------------------------

var pongRE = regexp.MustCompile(`^pong from (\S+) \(([^)]+)\) via (.+) in ([0-9.]+)ms\s*$`)

type pingPong struct {
	Node    string  `json:"node"`
	IP      string  `json:"ip"`
	Route   string  `json:"route"`
	Via     string  `json:"via"` // "direct" or "derp"
	DERP    string  `json:"derpRegion,omitempty"`
	Latency float64 `json:"latencyMs"`
}

type pingOut struct {
	Target     string        `json:"target"`
	Node       string        `json:"node,omitempty"`
	IP         string        `json:"ip,omitempty"`
	Local      bool          `json:"localNode"`
	Attempts   int           `json:"attempts"`
	Responses  int           `json:"responses"`
	Pongs      []pingPong    `json:"pongs"`
	LatencyMs  *latencyStats `json:"latencyMs,omitempty"`
	FinalRoute string        `json:"finalRoute,omitempty"`
	Direct     bool          `json:"directPath"`
	RawOutput  string        `json:"rawOutput"`
	Notes      []string      `json:"notes"`
}

type latencyStats struct {
	Min float64 `json:"min"`
	Avg float64 `json:"avg"`
	Max float64 `json:"max"`
}

func parsePingOutput(raw string) (node, ip string, pongs []pingPong, notes []string, local bool) {
	for _, line := range strings.Split(raw, "\n") {
		line = trimSpace(line)
		if line == "" {
			continue
		}
		if m := pongRE.FindStringSubmatch(line); m != nil {
			lat, _ := strconv.ParseFloat(m[4], 64)
			p := pingPong{Node: m[1], IP: m[2], Route: m[3], Latency: lat}
			if strings.HasPrefix(m[3], "DERP(") {
				p.Via = "derp"
				p.DERP = strings.TrimSuffix(strings.TrimPrefix(m[3], "DERP("), ")")
			} else {
				p.Via = "direct"
			}
			pongs = append(pongs, p)
			node, ip = m[1], m[2]
			continue
		}
		if strings.HasSuffix(line, "is local Tailscale IP") {
			local = true
		}
		notes = append(notes, line)
	}
	return node, ip, pongs, notes, local
}

// ---------------------------------------------------------------------------
// `tailscale whois --json`
// ---------------------------------------------------------------------------

type whoisJSON struct {
	Node struct {
		ID                   int64    `json:"ID"`
		StableID             string   `json:"StableID"`
		Name                 string   `json:"Name"`
		ComputedName         string   `json:"ComputedName"`
		ComputedNameWithHost string   `json:"ComputedNameWithHost"`
		User                 int64    `json:"User"`
		Addresses            []string `json:"Addresses"`
		AllowedIPs           []string `json:"AllowedIPs"`
		Online               bool     `json:"Online"`
		Created              string   `json:"Created"`
		KeyExpiry            string   `json:"KeyExpiry"`
		HomeDERP             int      `json:"HomeDERP"`
		Tags                 []string `json:"Tags"`
		Hostinfo             struct {
			OS       string `json:"OS"`
			Hostname string `json:"Hostname"`
		} `json:"Hostinfo"`
	} `json:"Node"`
	UserProfile struct {
		ID          int64  `json:"ID"`
		LoginName   string `json:"LoginName"`
		DisplayName string `json:"DisplayName"`
	} `json:"UserProfile"`
}

func sortDevices(ds []deviceOut) {
	sort.SliceStable(ds, func(i, j int) bool {
		if ds[i].Online != ds[j].Online {
			return ds[i].Online
		}
		return strings.ToLower(ds[i].Hostname) < strings.ToLower(ds[j].Hostname)
	})
}
