// Optional macOS helper. Only the parent process gets a data socket. No TUN,
// local TCP proxy, forwarded routes, control server override or shared keys.
package main

import (
	"bufio"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"path/filepath"
	"regexp"
	"syscall"
	"time"

	"openuu.local/tsnet/internal/packet"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tsnet"
	"tailscale.com/types/logger"
)

type peer struct {
	ID, HostName, DNSName string
	TailscaleIPs          any
	Online, Active        bool
	CurAddr, PeerRelay    string
}

func publicPeer(p *ipnstate.PeerStatus) peer {
	if p == nil {
		return peer{}
	}
	return peer{string(p.ID), p.HostName, p.DNSName, p.TailscaleIPs, p.Online, p.Active, p.CurAddr, p.PeerRelay}
}

type snapshot struct {
	BackendState, AuthURL string
	Self                  peer
	Peer                  map[string]peer
}

func main() {
	if len(os.Args) != 4 || !regexp.MustCompile("^ou-[a-f0-9]{32}$").MatchString(os.Args[3]) {
		os.Exit(2)
	}
	dir, socket := os.Args[1], os.Args[2]
	for _, path := range []string{dir, filepath.Dir(socket)} {
		info, err := os.Lstat(path)
		if err != nil || !filepath.IsAbs(path) || !info.IsDir() || info.Mode().Perm()&0077 != 0 {
			os.Exit(2)
		}
	}
	os.Unsetenv("TS_AUTHKEY")
	os.Unsetenv("TSNET_FORCE_LOGIN")
	srv := &tsnet.Server{Dir: dir, Hostname: os.Args[3], ControlURL: "https://controlplane.tailscale.com", UserLogf: logger.Discard}
	if err := run(srv, socket, os.Stdin, os.Stdout); err != nil {
		os.Exit(1)
	}
}

func run(s *tsnet.Server, path string, commands io.Reader, output io.Writer) error {
	l, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		return err
	}
	defer l.Close()
	if err := s.Start(); err != nil {
		return err
	}
	defer s.Close()
	client, err := s.LocalClient()
	if err != nil {
		return err
	}
	go func() {
		for {
			c, err := l.AcceptUnix()
			if err != nil {
				return
			}
			go serve(c, s)
		}
	}()
	stop := make(chan string, 1)
	go func() {
		scan := bufio.NewScanner(commands)
		if scan.Scan() {
			stop <- scan.Text()
		} else {
			stop <- ""
		}
	}()
	tick := time.NewTicker(2 * time.Second)
	defer tick.Stop()
	out := json.NewEncoder(output)
	for {
		ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		st, err := client.Status(ctx)
		cancel()
		msg := snapshot{BackendState: "Starting", Peer: map[string]peer{}}
		if err == nil {
			msg.BackendState = st.BackendState
			msg.Self = publicPeer(st.Self)
			if st.BackendState == "NeedsLogin" {
				msg.AuthURL = st.AuthURL
			}
			for _, p := range st.Peer {
				msg.Peer[string(p.ID)] = publicPeer(p)
			}
		}
		if err := out.Encode(msg); err != nil {
			return err
		}
		select {
		case action := <-stop:
			if action == "logout" {
				ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
				defer cancel()
				return client.Logout(ctx)
			}
			return nil
		case <-tick.C:
		}
	}
}

// The parent sends one end of a connected datagram pair with SCM_RIGHTS.
// Keeping the stream open ties each UDP socket's lifetime to its Quinn endpoint.
func serve(c *net.UnixConn, s *tsnet.Server) {
	defer c.Close()
	c.SetReadDeadline(time.Now().Add(5 * time.Second))
	var hello [3]byte
	oob := make([]byte, syscall.CmsgSpace(4))
	n, m, _, _, err := c.ReadMsgUnix(hello[:1], oob)
	if err != nil || n != 1 {
		return
	}
	file, err := receive(oob[:m])
	if err != nil {
		return
	}
	defer file.Close()
	if hello[0] != 1 {
		return
	}
	if _, err = io.ReadFull(c, hello[1:]); err != nil {
		return
	}
	c.SetReadDeadline(time.Time{})
	local, err := net.FileConn(file)
	if err != nil {
		return
	}
	defer local.Close()
	go func() { var b [1]byte; c.Read(b[:]); local.Close() }()
	ip, _ := s.TailscaleIPs()
	if !ip.Is4() {
		return
	}
	packet.Serve(local, s, ip, binary.BigEndian.Uint16(hello[1:]))
}

func receive(buf []byte) (*os.File, error) {
	msgs, err := syscall.ParseSocketControlMessage(buf)
	if err != nil {
		return nil, err
	}
	var fds []int
	for i := range msgs {
		if rights, err := syscall.ParseUnixRights(&msgs[i]); err == nil {
			fds = append(fds, rights...)
		}
	}
	if len(fds) != 1 {
		for _, fd := range fds {
			syscall.Close(fd)
		}
		return nil, errors.New("expected one datagram socket")
	}
	syscall.CloseOnExec(fds[0])
	return os.NewFile(uintptr(fds[0]), "datagrams"), nil
}
