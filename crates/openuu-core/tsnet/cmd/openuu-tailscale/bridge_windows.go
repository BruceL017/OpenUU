package main

import (
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"io"
	"net"
	"os"
	"os/user"
	"path/filepath"
	"regexp"
	"time"

	"github.com/tailscale/go-winio"
	"openuu.local/tsnet/internal/packet"
	"tailscale.com/tsnet"
)

func validPaths(dir, token string) bool {
	info, err := os.Lstat(dir)
	return err == nil && info.IsDir() && filepath.IsAbs(dir) && regexp.MustCompile("^[a-f0-9]{64}$").MatchString(token)
}

// The GUI supplies a fresh random token for each launch. The pipe is local
// only. Authorize the launching Windows account, never other desktop users.
func listen(token string) (net.Listener, error) {
	u, err := user.Current()
	if err != nil {
		return nil, err
	}
	path := fmt.Sprintf(`\\.\pipe\OpenUU-ts-%x`, sha256.Sum256([]byte(token)))
	return winio.ListenPipe(path, &winio.PipeConfig{
		SecurityDescriptor: "D:P(D;;GA;;;NU)(A;;GA;;;" + u.Uid + ")",
		InputBufferSize:    256 * 1024, OutputBufferSize: 256 * 1024,
	})
}

// Windows pipes are byte streams. Keep each QUIC datagram together even
// when reads are fragmented or several writes arrive at once.
type framedPipe struct{ net.Conn }

func (p framedPipe) Read(b []byte) (int, error) {
	var header [2]byte
	if _, err := io.ReadFull(p.Conn, header[:]); err != nil {
		return 0, err
	}
	n := int(binary.BigEndian.Uint16(header[:]))
	if n == 0 || n > len(b) {
		return 0, io.ErrShortBuffer
	}
	return io.ReadFull(p.Conn, b[:n])
}

func (p framedPipe) Write(b []byte) (int, error) {
	var frame [1208]byte
	if len(b) > 1206 {
		return 0, io.ErrShortBuffer
	}
	binary.BigEndian.PutUint16(frame[:2], uint16(len(b)))
	copy(frame[2:], b)
	n, err := p.Conn.Write(frame[:len(b)+2])
	if err != nil {
		return 0, err
	}
	if n != len(b)+2 {
		return 0, io.ErrShortWrite
	}
	return len(b), nil
}

func serve(c net.Conn, s *tsnet.Server) {
	defer c.Close()
	c.SetReadDeadline(time.Now().Add(5 * time.Second))
	var hello [3]byte
	if _, err := io.ReadFull(c, hello[:]); err != nil || hello[0] != 1 {
		return
	}
	c.SetReadDeadline(time.Time{})
	ip, _ := s.TailscaleIPs()
	if ip.Is4() {
		packet.Serve(framedPipe{c}, s, ip, binary.BigEndian.Uint16(hello[1:]))
	}
}
