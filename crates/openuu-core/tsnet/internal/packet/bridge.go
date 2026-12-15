package packet

import (
	"encoding/binary"
	"errors"
	"net"
	"net/netip"
	"syscall"
	"tailscale.com/net/tsaddr"
	"tailscale.com/tsnet"
)

// The private SOCK_DGRAM pair preserves packet boundaries and backpressure.
// Each frame is IPv4 + big-endian port + QUIC bytes. The first frame announces
// the bound address (6 bytes) or a sanitized error (leading zero).
func header(b []byte, ap netip.AddrPort) {
	ip := ap.Addr().As4()
	copy(b, ip[:])
	binary.BigEndian.PutUint16(b[4:], ap.Port())
}

func Serve(local net.Conn, server *tsnet.Server, self netip.Addr, port uint16) {
	udp, err := server.ListenPacket("udp4", netip.AddrPortFrom(self, port).String())
	if err != nil {
		local.Write([]byte("\x00tsnet UDP bind failed"))
		return
	}
	defer udp.Close()
	var addr [6]byte
	header(addr[:], netip.AddrPortFrom(self, uint16(udp.LocalAddr().(*net.UDPAddr).Port)))
	if _, err := local.Write(addr[:]); err != nil {
		return
	}
	go func() {
		defer local.Close()
		var b [65542]byte
		for {
			size, src, err := udp.ReadFrom(b[6:])
			if err != nil {
				return
			}
			ap := src.(*net.UDPAddr).AddrPort()
			if !tsaddr.IsTailscaleIPv4(ap.Addr().Unmap()) || size == 0 || size > 1200 {
				continue
			}
			header(b[:], netip.AddrPortFrom(ap.Addr().Unmap(), ap.Port()))
			if _, err := local.Write(b[:6+size]); err != nil && !errors.Is(err, syscall.ENOBUFS) {
				return
			}
		}
	}()
	var b [1206]byte
	for {
		size, err := local.Read(b[:])
		if err != nil {
			return
		}
		if size <= 6 {
			continue
		}
		ip := netip.AddrFrom4([4]byte(b[:4]))
		if !tsaddr.IsTailscaleIPv4(ip) {
			continue
		}
		dst := netip.AddrPortFrom(ip, binary.BigEndian.Uint16(b[4:6]))
		if _, err := udp.WriteTo(b[6:size], net.UDPAddrFromAddrPort(dst)); err != nil && !errors.Is(err, syscall.ENOBUFS) {
			return
		}
	}
}
