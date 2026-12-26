package main

import (
	"context"
	"encoding/json"
	"fmt"
	"math"
	"strconv"
	"strings"
	"time"
)

type tool struct {
	Name        string          `json:"name"`
	Title       string          `json:"title,omitempty"`
	Description string          `json:"description"`
	InputSchema json.RawMessage `json:"inputSchema"`
	Annotations map[string]any  `json:"annotations,omitempty"`
	handler     func(ctx context.Context, args json.RawMessage) (any, error)
}

func (t *tool) invoke(ctx context.Context, args json.RawMessage) (string, error) {
	out, err := t.handler(ctx, args)
	if err != nil {
		return "", err
	}
	return pretty(out), nil
}

func round1(f float64) float64 { return math.Round(f*10) / 10 }
func round2(f float64) float64 { return math.Round(f*100) / 100 }

var registry = []*tool{
	{
		Name:  "tailscale_list_devices",
		Title: "List tailnet devices",
		Description: "List every device in breadway's tailnet (including this machine unless includeSelf is false): " +
			"hostname, DNS name, OS, Tailscale IPv4/IPv6 addresses, whether it is online, when it was last seen and " +
			"last handshaked, the DERP relay / direct endpoint currently in use, traffic counters and exit-node flags. " +
			"Online devices are listed first. Read-only.",
		InputSchema: json.RawMessage(`{
  "type": "object",
  "properties": {
    "onlineOnly": {"type": "boolean", "description": "Only include devices that are currently online.", "default": false},
    "includeSelf": {"type": "boolean", "description": "Include this machine (BOS) in the list.", "default": true}
  },
  "additionalProperties": false
}`),
		Annotations: map[string]any{"readOnlyHint": true, "idempotentHint": true, "openWorldHint": false},
		handler:     handleListDevices,
	},
	{
		Name:  "tailscale_status",
		Title: "Tailnet and node status",
		Description: "Current status of this machine's Tailscale client and of the tailnet it is joined to: " +
			"whether Tailscale is up (backend state and TUN device), version, tailnet name, MagicDNS suffix, this " +
			"node's own hostname and IPs, its relay/direct path, active exit node, peer counts and any health " +
			"warnings Tailscale reports. Read-only.",
		InputSchema: json.RawMessage(`{"type": "object", "properties": {}, "additionalProperties": false}`),
		Annotations: map[string]any{"readOnlyHint": true, "idempotentHint": true, "openWorldHint": false},
		handler:     handleStatus,
	},
	{
		Name:  "tailscale_ping",
		Title: "Ping a device",
		Description: "Ping a device over the Tailscale/WireGuard layer with `tailscale ping` and report the real " +
			"round-trip latency and the route each reply took: a direct endpoint such as 192.0.2.1:41641, or a " +
			"DERP relay such as DERP(sin). Target may be a hostname (e.g. workstation), a MagicDNS name or a Tailscale IP. " +
			"Returns per-ping latencies, min/avg/max, whether a direct path was established, and the raw CLI output. " +
			"Read-only: it sends pings, it does not change configuration.",
		InputSchema: json.RawMessage(`{
  "type": "object",
  "properties": {
    "target": {"type": "string", "description": "Hostname, MagicDNS name or Tailscale IP to ping, e.g. \"workstation\" or \"100.64.0.1\"."},
    "count": {"type": "integer", "minimum": 1, "maximum": 10, "description": "Number of pings to send (default 3).", "default": 3},
    "timeoutSec": {"type": "integer", "minimum": 1, "maximum": 30, "description": "Timeout per ping in seconds (default 5).", "default": 5},
    "stopWhenDirect": {"type": "boolean", "description": "Stop early once a direct (non-DERP) path is established, like the CLI default. Default false so all pings are measured.", "default": false}
  },
  "required": ["target"],
  "additionalProperties": false
}`),
		Annotations: map[string]any{"readOnlyHint": true, "idempotentHint": true, "openWorldHint": true},
		handler:     handlePing,
	},
	{
		Name:  "tailscale_whois",
		Title: "Identify a Tailscale IP",
		Description: "Map a Tailscale IP address (IPv4 or IPv6) to the device and user it belongs to: hostname, " +
			"DNS name, OS, online state, tags, creation and key-expiry dates, home DERP region, and the " +
			"login/display name of the owning user. Use it after seeing an address in logs, netstat or a ping. Read-only.",
		InputSchema: json.RawMessage(`{
  "type": "object",
  "properties": {
    "ip": {"type": "string", "description": "Tailscale IP to look up, e.g. \"100.64.0.1\" or \"fd7a:115c:a1e0::1\"."}
  },
  "required": ["ip"],
  "additionalProperties": false
}`),
		Annotations: map[string]any{"readOnlyHint": true, "idempotentHint": true, "openWorldHint": false},
		handler:     handleWhois,
	},
	{
		Name:  "tailscale_netcheck",
		Title: "Network conditions (netcheck)",
		Description: "Run `tailscale netcheck` and report the network conditions this machine sees: UDP working, " +
			"IPv4/IPv6 availability and public addresses, NAT port-mapping method (UPnP/PMP/PCP), whether the " +
			"NAT mapping varies by destination, captive portal detection, the preferred DERP region and measured " +
			"latency to the nearest DERP regions (sorted). Takes a few seconds because it probes STUN/DERP servers. Read-only.",
		InputSchema: json.RawMessage(`{
  "type": "object",
  "properties": {
    "includeAllRegions": {"type": "boolean", "description": "Return latency for every DERP region instead of the 8 nearest (default false).", "default": false}
  },
  "additionalProperties": false
}`),
		Annotations: map[string]any{"readOnlyHint": true, "idempotentHint": false, "openWorldHint": true},
		handler:     handleNetcheck,
	},
	{
		Name:  "tailscale_dns_status",
		Title: "DNS and MagicDNS settings",
		Description: "Report DNS as Tailscale sees it: whether MagicDNS is enabled, the tailnet's MagicDNS suffix, " +
			"this node's DNS name, whether Tailscale is handling DNS on this device, the global resolvers in " +
			"preference order, split-DNS routes, search domains, HTTPS certificate domains, and any system DNS " +
			"error (e.g. resolv.conf conflicts). Read-only.",
		InputSchema: json.RawMessage(`{"type": "object", "properties": {}, "additionalProperties": false}`),
		Annotations: map[string]any{"readOnlyHint": true, "idempotentHint": true, "openWorldHint": false},
		handler:     handleDNSStatus,
	},
}

func toolDefinitions() []*tool { return registry }

func lookupTool(name string) *tool {
	for _, t := range registry {
		if t.Name == name {
			return t
		}
	}
	return nil
}

// ---------------------------------------------------------------------------

func handleListDevices(ctx context.Context, args json.RawMessage) (any, error) {
	var p struct {
		OnlineOnly  bool  `json:"onlineOnly"`
		IncludeSelf *bool `json:"includeSelf"`
	}
	if len(args) > 0 {
		if err := json.Unmarshal(args, &p); err != nil {
			return nil, fmt.Errorf("invalid arguments: %v", err)
		}
	}
	includeSelf := true
	if p.IncludeSelf != nil {
		includeSelf = *p.IncludeSelf
	}

	st, err := fetchStatus(ctx)
	if err != nil {
		return nil, err
	}

	devices := []deviceOut{}
	online := 0
	for _, peer := range st.Peer {
		if p.OnlineOnly && !peer.Online {
			continue
		}
		if peer.Online {
			online++
		}
		devices = append(devices, deviceFromPeer(st, peer))
	}
	if includeSelf && st.Self != nil && !p.OnlineOnly {
		self := deviceFromPeer(st, st.Self)
		self.Online = st.BackendState == "Running"
		devices = append(devices, self)
	}
	sortDevices(devices)

	tailnet := ""
	magicEnabled := false
	if st.CurrentTailnet != nil {
		tailnet = st.CurrentTailnet.Name
		magicEnabled = st.CurrentTailnet.MagicDNSEnabled
	}
	res := map[string]any{
		"tailnet":      tailnet,
		"magicDNS":     map[string]any{"enabled": magicEnabled, "suffix": st.MagicDNSSuffix},
		"devices":      devices,
		"totalDevices": len(devices),
		"onlinePeers":  online,
		"tailscaleUp":  st.BackendState == "Running",
		"notes": []string{
			"lastSeen is empty for devices that are currently online; Tailscale reports a last-seen time only after a device goes offline.",
		},
	}
	if st.BackendState != "Running" {
		res["warning"] = "This machine's Tailscale backend state is " + st.BackendState + "; the device list may be stale. This server does not change state."
	}
	return res, nil
}

func handleStatus(ctx context.Context, args json.RawMessage) (any, error) {
	st, err := fetchStatus(ctx)
	if err != nil {
		return nil, err
	}

	total, online := len(st.Peer), 0
	exitPeers := []string{}
	for _, p := range st.Peer {
		if p.Online {
			online++
		}
		if p.ExitNode {
			exitPeers = append(exitPeers, p.HostName)
		}
	}

	self := map[string]any{}
	if st.Self != nil {
		self = map[string]any{
			"hostname":       st.Self.HostName,
			"dnsName":        strings.TrimSuffix(st.Self.DNSName, "."),
			"os":             st.Self.OS,
			"ips":            st.Self.TailscaleIPs,
			"online":         st.Self.Online,
			"relay":          st.Self.Relay,
			"directEndpoint": st.Self.CurAddr,
			"user":           peerUser(st, st.Self),
			"keyExpiry":      normalizeTime(st.Self.KeyExpiry),
		}
	}

	currentTailnet := map[string]any{}
	if st.CurrentTailnet != nil {
		currentTailnet = map[string]any{
			"name":            st.CurrentTailnet.Name,
			"magicDNSEnabled": st.CurrentTailnet.MagicDNSEnabled,
			"magicDNSSuffix":  st.CurrentTailnet.MagicDNSSuffix,
		}
	}

	health := st.Health
	if health == nil {
		health = []string{}
	}

	res := map[string]any{
		"up":                 st.BackendState == "Running",
		"backendState":       st.BackendState,
		"tunDevice":          st.TUN,
		"version":            st.Version,
		"hasNodeKey":         st.HaveNodeKey,
		"tailnet":            currentTailnet,
		"magicDNSSuffix":     st.MagicDNSSuffix,
		"self":               self,
		"tailscaleIPs":       st.TailscaleIPs,
		"exitNodeInUse":      len(exitPeers) > 0,
		"exitNodesAvailable": exitPeers,
		"peers":              map[string]any{"total": total, "online": online, "offline": total - online},
		"health":             health,
	}
	if st.AuthURL != "" {
		res["loginURL"] = st.AuthURL
	}
	if st.BackendState != "Running" {
		res["hint"] = "Tailscale is not running on this machine (backend state " + st.BackendState + "). This server does not change state."
	}
	return res, nil
}

func handlePing(ctx context.Context, args json.RawMessage) (any, error) {
	var p struct {
		Target         string `json:"target"`
		Count          int    `json:"count"`
		TimeoutSec     int    `json:"timeoutSec"`
		StopWhenDirect *bool  `json:"stopWhenDirect"`
	}
	if err := json.Unmarshal(args, &p); err != nil {
		return nil, fmt.Errorf("invalid arguments: %v", err)
	}
	p.Target = trimSpace(p.Target)
	if p.Target == "" {
		return nil, fmt.Errorf("target is required (a hostname such as workstation, a MagicDNS name, or a Tailscale IP)")
	}
	if strings.HasPrefix(p.Target, "-") {
		return nil, fmt.Errorf("target must not start with '-'")
	}
	if p.Count == 0 {
		p.Count = 3
	}
	if p.Count < 1 || p.Count > 10 {
		return nil, fmt.Errorf("count must be between 1 and 10")
	}
	if p.TimeoutSec == 0 {
		p.TimeoutSec = 5
	}
	if p.TimeoutSec < 1 || p.TimeoutSec > 30 {
		return nil, fmt.Errorf("timeoutSec must be between 1 and 30")
	}
	stopWhenDirect := false
	if p.StopWhenDirect != nil {
		stopWhenDirect = *p.StopWhenDirect
	}

	tsArgs := []string{"ping", "--c", strconv.Itoa(p.Count), "--timeout", fmt.Sprintf("%ds", p.TimeoutSec)}
	if !stopWhenDirect {
		tsArgs = append(tsArgs, "--until-direct=false")
	}
	tsArgs = append(tsArgs, p.Target)

	budget := time.Duration(p.Count*p.TimeoutSec+15) * time.Second
	out, errOut, runErr := runTS(ctx, budget, tsArgs...)
	raw := strings.TrimSpace(out + "\n" + errOut)

	node, ip, pongs, notes, local := parsePingOutput(raw)

	res := pingOut{
		Target:    p.Target,
		Node:      node,
		IP:        ip,
		Local:     local,
		Attempts:  p.Count,
		Responses: len(pongs),
		Pongs:     pongs,
		RawOutput: raw,
		Notes:     notes,
	}
	if res.Pongs == nil {
		res.Pongs = []pingPong{}
	}
	if res.Notes == nil {
		res.Notes = []string{}
	}
	if len(pongs) > 0 {
		min, max, sum := pongs[0].Latency, pongs[0].Latency, 0.0
		for _, pg := range pongs {
			if pg.Latency < min {
				min = pg.Latency
			}
			if pg.Latency > max {
				max = pg.Latency
			}
			sum += pg.Latency
			if pg.Via == "direct" {
				res.Direct = true
			}
		}
		res.LatencyMs = &latencyStats{Min: min, Avg: round2(sum / float64(len(pongs))), Max: max}
		res.FinalRoute = pongs[len(pongs)-1].Route
	}

	if runErr != nil {
		// Timeouts and non-zero exits still carry useful CLI output; keep it.
		if len(pongs) == 0 {
			return nil, fmt.Errorf("%v\nCLI output:\n%s", runErr, raw)
		}
		res.Notes = append(res.Notes, fmt.Sprintf("CLI exited non-zero: %v", runErr))
	}
	if len(pongs) == 0 && local {
		res.Notes = append(res.Notes, "Target is this machine's own Tailscale IP, so there is no network round trip to measure.")
	}
	return res, nil
}

func handleWhois(ctx context.Context, args json.RawMessage) (any, error) {
	var p struct {
		IP string `json:"ip"`
	}
	if err := json.Unmarshal(args, &p); err != nil {
		return nil, fmt.Errorf("invalid arguments: %v", err)
	}
	ip := trimSpace(p.IP)
	if ip == "" {
		return nil, fmt.Errorf("ip is required, e.g. 100.64.0.1")
	}
	if strings.HasPrefix(ip, "-") {
		return nil, fmt.Errorf("ip must not start with '-'")
	}

	var w whoisJSON
	if err := runTSJSON(ctx, 15*time.Second, &w, "whois", "--json", ip); err != nil {
		return nil, fmt.Errorf("%v\n(only Tailscale addresses can be looked up: 100.64.0.0/10 or fd7a:115c:a1e0::/48)", err)
	}

	// whois omits OS and online state for this machine's own node, so take
	// those from `status --json` when we can match the node there.
	hostname := w.Node.Hostinfo.Hostname
	osName := w.Node.Hostinfo.OS
	online := w.Node.Online
	isSelf := false
	if st, err := fetchStatus(ctx); err == nil {
		if st.Self != nil && strings.EqualFold(strings.TrimSuffix(st.Self.DNSName, "."), strings.TrimSuffix(w.Node.Name, ".")) {
			isSelf = true
			if osName == "" {
				osName = st.Self.OS
			}
			online = st.BackendState == "Running"
			if hostname == "" {
				hostname = st.Self.HostName
			}
		} else {
			for _, peer := range st.Peer {
				if strings.EqualFold(strings.TrimSuffix(peer.DNSName, "."), strings.TrimSuffix(w.Node.Name, ".")) {
					if osName == "" {
						osName = peer.OS
					}
					online = peer.Online
					if hostname == "" {
						hostname = peer.HostName
					}
					break
				}
			}
		}
	}

	return map[string]any{
		"ip":     ip,
		"isSelf": isSelf,
		"node": map[string]any{
			"hostname":     hostname,
			"dnsName":      strings.TrimSuffix(w.Node.Name, "."),
			"computedName": w.Node.ComputedName,
			"os":           osName,
			"online":       online,
			"addresses":    w.Node.Addresses,
			"tags":         w.Node.Tags,
			"created":      w.Node.Created,
			"keyExpiry":    normalizeTime(w.Node.KeyExpiry),
			"homeDERP":     w.Node.HomeDERP,
			"stableID":     w.Node.StableID,
		},
		"user": map[string]any{
			"id":          w.UserProfile.ID,
			"loginName":   w.UserProfile.LoginName,
			"displayName": w.UserProfile.DisplayName,
		},
	}, nil
}

func handleNetcheck(ctx context.Context, args json.RawMessage) (any, error) {
	var p struct {
		IncludeAllRegions bool `json:"includeAllRegions"`
	}
	if len(args) > 0 {
		if err := json.Unmarshal(args, &p); err != nil {
			return nil, fmt.Errorf("invalid arguments: %v", err)
		}
	}

	var nc netcheckJSON
	if err := runTSJSON(ctx, 75*time.Second, &nc, "netcheck", "--format", "json"); err != nil {
		return nil, err
	}
	names := derpNames(ctx)

	lat := make([]derpLatency, 0, len(nc.RegionLatency))
	for id, nanos := range nc.RegionLatency {
		d := derpLatency{Region: id, Ms: round1(nanos / 1e6)}
		if n, ok := names[id]; ok {
			d.Code, d.Name = n.Code, n.Name
		}
		lat = append(lat, d)
	}
	// Insertion sort by latency (small list, avoids extra imports).
	for i := 1; i < len(lat); i++ {
		for j := i; j > 0 && lat[j].Ms < lat[j-1].Ms; j-- {
			lat[j], lat[j-1] = lat[j-1], lat[j]
		}
	}
	if !p.IncludeAllRegions && len(lat) > 8 {
		lat = lat[:8]
	}

	preferred := map[string]any{"id": nc.PreferredDERP}
	if n, ok := names[strconv.Itoa(nc.PreferredDERP)]; ok {
		preferred["code"], preferred["name"] = n.Code, n.Name
	}

	portMapping := "none"
	switch {
	case nc.UPnP:
		portMapping = "UPnP"
	case nc.PMP:
		portMapping = "PMP"
	case nc.PCP:
		portMapping = "PCP"
	}
	captive := false
	if nc.CaptivePortal != nil {
		captive = *nc.CaptivePortal
	}

	return map[string]any{
		"udpWorking":            nc.UDP,
		"ipv4":                  map[string]any{"available": nc.IPv4, "canSend": nc.IPv4CanSend, "publicAddress": nc.GlobalV4},
		"ipv6":                  map[string]any{"available": nc.IPv6, "canSend": nc.IPv6CanSend, "osHasIPv6": nc.OSHasIPv6, "publicAddress": nc.GlobalV6},
		"icmpv4":                nc.ICMPv4,
		"portMapping":           portMapping,
		"mappingVariesByDestIP": nc.MappingVariesByDestIP,
		"captivePortal":         captive,
		"preferredDERP":         preferred,
		"derpLatencyMs":         lat,
		"regionCount":           len(nc.RegionLatency),
		"checkedAt":             nc.Now,
	}, nil
}

func handleDNSStatus(ctx context.Context, args json.RawMessage) (any, error) {
	var d tsDNSStatus
	if err := runTSJSON(ctx, 15*time.Second, &d, "dns", "status", "--json"); err != nil {
		return nil, err
	}

	tailnet := ""
	if st, err := fetchStatus(ctx); err == nil && st.CurrentTailnet != nil {
		tailnet = st.CurrentTailnet.Name
	}

	resolvers := make([]string, 0, len(d.Resolvers))
	for _, r := range d.Resolvers {
		resolvers = append(resolvers, r.Addr)
	}
	split := map[string][]string{}
	for name, rs := range d.SplitDNSRoutes {
		addrs := make([]string, 0, len(rs))
		for _, r := range rs {
			addrs = append(addrs, r.Addr)
		}
		split[name] = addrs
	}

	magic := map[string]any{}
	if d.CurrentTailnet != nil {
		magic = map[string]any{
			"enabled":     d.CurrentTailnet.MagicDNSEnabled,
			"suffix":      d.CurrentTailnet.MagicDNSSuffix,
			"selfDNSName": strings.TrimSuffix(d.CurrentTailnet.SelfDNSName, "."),
		}
	}

	res := map[string]any{
		"tailnet":             tailnet,
		"tailscaleHandlesDNS": d.TailscaleDNS,
		"magicDNS":            magic,
		"resolvers":           resolvers,
		"splitDNS":            split,
		"searchDomains":       d.SearchDomains,
		"certDomains":         d.CertDomains,
		"exitNodeFiltered":    d.ExitNodeFilteredSet,
		"notes": []string{
			"`tailscale dns query <name>` needs root or the tailscale operator flag, so direct name lookups are not exposed here.",
			"resolvers are the tailnet's global DNS resolvers in preference order; splitDNS maps domains to the resolvers that serve them.",
		},
	}
	if d.SystemDNSError != "" {
		res["systemDNSError"] = d.SystemDNSError
	}
	return res, nil
}
