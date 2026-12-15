// OpenUU's optional in-process tsnet transport. No TUN or loopback UDP listener.
package main

/*
#include <stdint.h>
*/
import "C"

import (
	"context"
	"encoding/binary"
	"errors"
	"net"
	"net/netip"
	"openuu.local/tsnet/internal/packet"
	"os"
	"path/filepath"
	"runtime/cgo"
	"strings"
	"sync"
	"time"

	"tailscale.com/net/tsaddr"
	"tailscale.com/tsnet"
	"tailscale.com/types/logger"
)

func main() {}

// A single embedded node serves all Quinn endpoints in this process.
type node struct {
	server *tsnet.Server
	ip     netip.Addr
	refs   int
	stop   context.CancelFunc
	direct map[uint32]bool
}

var nodes = struct {
	sync.Mutex
	byDir map[string]*node
}{byDir: make(map[string]*node)}

func acquire(dir, control, name, enrollment string) (*node, error) {
	nodes.Lock()
	defer nodes.Unlock()
	if n := nodes.byDir[dir]; n != nil {
		n.refs++
		return n, nil
	}
	if !filepath.IsAbs(dir) {
		return nil, errors.New("expected absolute state directory")
	}
	if err := os.MkdirAll(dir, 0700); err != nil {
		return nil, errors.New("cannot create state directory")
	}
	info, err := os.Lstat(dir)
	if err != nil || !info.IsDir() || info.Mode().Perm()&0077 != 0 {
		return nil, errors.New("state directory must be private (0700)")
	}
	// Never pass an enrollment key on the command line or print it on errors.
	var key string
	path := filepath.Join(dir, "authkey")
	if name != "" {
		key = enrollment
	} else if info, err := os.Lstat(path); err == nil {
		if !info.Mode().IsRegular() || info.Mode().Perm()&0077 != 0 {
			return nil, errors.New("authkey must be a private file (0600)")
		}
		b, err := os.ReadFile(path)
		if err != nil {
			return nil, errors.New("cannot read authkey")
		}
		key = strings.TrimSpace(string(b))
	}
	if _, err := os.Stat(filepath.Join(dir, "tailscaled.state")); err != nil && key == "" {
		return nil, errors.New("first enrollment requires authkey in state directory")
	}
	if name == "" {
		name = "openuu"
	}
	s := &tsnet.Server{Dir: dir, Hostname: name, AuthKey: key, ControlURL: control, UserLogf: logger.Discard}
	ctx, cancel := context.WithTimeout(context.Background(), 25*time.Second)
	defer cancel()
	if err := s.Start(); err != nil {
		return nil, errors.New("tsnet start failed")
	}
	if _, err := s.Up(ctx); err != nil {
		s.Close()
		return nil, errors.New("tsnet join failed: check enrollment and connectivity")
	}
	ip, _ := s.TailscaleIPs()
	if !tsaddr.IsTailscaleIPv4(ip) {
		s.Close()
		return nil, errors.New("tsnet needs a tailnet IPv4 address")
	}
	watch, stop := context.WithCancel(context.Background())
	n := &node{server: s, ip: ip, refs: 1, stop: stop}
	go n.watchPaths(watch)
	nodes.byDir[dir] = n
	return n, nil
}

func (n *node) release() {
	nodes.Lock()
	defer nodes.Unlock()
	n.refs--
	if n.refs == 0 {
		n.stop()
		delete(nodes.byDir, n.server.Dir)
		n.server.Close()
	}
}

func bridge(local net.Conn, dir, control, name, enrollment string, port uint16) {
	defer local.Close()
	n, err := acquire(dir, control, name, enrollment)
	if err != nil {
		local.Write([]byte("\x00" + err.Error()))
		return
	}
	defer n.release()
	packet.Serve(local, n.server, n.ip, port)
}

//export openuu_ts_open
func openuu_ts_open(fd C.int, directory, controlURL, hostname, auth *C.char, port C.uint16_t) C.uintptr_t {
	f := os.NewFile(uintptr(fd), "openuu-tsnet")
	conn, err := net.FileConn(f)
	f.Close()
	if err != nil {
		return 0
	}
	go bridge(conn, C.GoString(directory), C.GoString(controlURL), C.GoString(hostname), C.GoString(auth), uint16(port))
	return C.uintptr_t(cgo.NewHandle(conn))
}

//export openuu_ts_close
func openuu_ts_close(handle C.uintptr_t) {
	h := cgo.Handle(handle)
	h.Value().(net.Conn).Close()
	h.Delete()
}

// Find the peer by its OpenUU-derived hostname. This is a routing hint only.
// QUIC still pins the certificate from the authenticated OpenUU ticket.
// High bits report the active WireGuard path (1 relay, 2 direct, 0 unknown).
//
//export openuu_ts_lookup
func openuu_ts_lookup(directory, hostname *C.char) C.uint64_t {
	dir, host := C.GoString(directory), C.GoString(hostname)
	nodes.Lock()
	n := nodes.byDir[dir]
	if n != nil {
		n.refs++
	}
	nodes.Unlock()
	if n == nil {
		return 0
	}
	defer n.release()
	client, err := n.server.LocalClient()
	if err != nil {
		return 0
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	status, err := client.Status(ctx)
	if err != nil {
		return 0
	}
	for _, p := range status.Peer {
		if p.HostName != host {
			continue
		}
		var route uint64
		if p.CurAddr != "" && p.PeerRelay == "" {
			route = 2
		} else if p.Active && (p.Relay != "" || p.PeerRelay != "") {
			route = 1
		}
		for _, ip := range p.TailscaleIPs {
			if tsaddr.IsTailscaleIPv4(ip) {
				addr := ip.As4()
				return C.uint64_t(route<<32 | uint64(binary.BigEndian.Uint32(addr[:])))
			}
		}
	}
	return 0
}

// Never infer a direct internet path just from a successful overlay QUIC dial.
// Read status off the media path. Missing or ambiguous observations use the
// conservative relay profile until the next poll.
func (n *node) watchPaths(ctx context.Context) {
	client, err := n.server.LocalClient()
	if err != nil {
		return
	}
	timer := time.NewTicker(time.Second)
	defer timer.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-timer.C:
		}
		poll, cancel := context.WithTimeout(ctx, time.Second)
		status, err := client.Status(poll)
		cancel()
		direct := make(map[uint32]bool)
		if err == nil {
			for _, p := range status.Peer {
				if !p.Active || p.CurAddr == "" || p.PeerRelay != "" {
					continue
				}
				for _, ip := range p.TailscaleIPs {
					if ip.Is4() {
						v := ip.As4()
						direct[binary.BigEndian.Uint32(v[:])] = true
					}
				}
			}
		}
		nodes.Lock()
		n.direct = direct
		nodes.Unlock()
	}
}

//export openuu_ts_direct
func openuu_ts_direct(peer C.uint32_t) C.int {
	if !nodes.TryLock() {
		return 0
	}
	defer nodes.Unlock()
	if len(nodes.byDir) == 1 {
		for _, n := range nodes.byDir {
			if n.direct[uint32(peer)] {
				return 1
			}
		}
	}
	return 0
}
