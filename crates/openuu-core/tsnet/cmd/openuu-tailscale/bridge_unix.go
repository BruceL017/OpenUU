//go:build !windows

package main

import (
	"encoding/binary"
	"errors"
	"io"
	"net"
	"os"
	"path/filepath"
	"syscall"
	"time"

	"openuu.local/tsnet/internal/packet"
	"tailscale.com/tsnet"
)

func validPaths(dir, socket string) bool {
	for _, path := range []string{dir, filepath.Dir(socket)} {
		info, err := os.Lstat(path)
		if err != nil || !filepath.IsAbs(path) || !info.IsDir() || info.Mode().Perm()&0077 != 0 {
			return false
		}
	}
	return true
}
func listen(path string) (net.Listener, error) {
	return net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
}

// The parent sends one end of a connected datagram pair with SCM_RIGHTS.
// Keeping the stream open ties each UDP socket's lifetime to its Quinn endpoint.
func serve(conn net.Conn, s *tsnet.Server) {
	c := conn.(*net.UnixConn)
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
