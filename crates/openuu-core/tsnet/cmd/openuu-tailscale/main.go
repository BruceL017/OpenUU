// Optional desktop helper. Only the parent process gets a data socket. No TUN,
// local TCP proxy, forwarded routes, control server override or shared keys.
package main

import (
	"bufio"
	"context"

	"encoding/json"

	"io"

	"os"

	"regexp"

	"time"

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
	if !validPaths(dir, socket) {
		os.Exit(2)
	}
	os.Unsetenv("TS_AUTHKEY")
	os.Unsetenv("TSNET_FORCE_LOGIN")
	srv := &tsnet.Server{Dir: dir, Hostname: os.Args[3], ControlURL: "https://controlplane.tailscale.com", UserLogf: logger.Discard}
	if err := run(srv, socket, os.Stdin, os.Stdout); err != nil {
		os.Exit(1)
	}
}

func run(s *tsnet.Server, path string, commands io.Reader, output io.Writer) error {
	l, err := listen(path)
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
			c, err := l.Accept()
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
