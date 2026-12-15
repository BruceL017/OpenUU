package main

import (
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"testing"

	"tailscale.com/tstest/integration"
	"tailscale.com/tstest/integration/testcontrol"
	"tailscale.com/types/logger"
)

// Only a local control plane and local DERP/STUN are used. The Rust test
// binary contains the same statically linked tsnet implementation as OpenUU.
func TestOpenUU(t *testing.T) {
	binary := os.Getenv("OPENUU_TEST_BINARY")
	if binary == "" {
		t.Skip("run scripts/test-tsnet.sh")
	}
	control := &testcontrol.Server{
		DERPMap: integration.RunDERPAndSTUN(t, logger.Discard, "127.0.0.1"),
		Logf:    logger.Discard,
	}
	control.HTTPTestServer = httptest.NewServer(control)
	defer control.HTTPTestServer.Close()
	root := t.TempDir()
	for _, name := range []string{"host", "client", "ffi-peer"} {
		path := filepath.Join(root, name)
		if err := os.Mkdir(path, 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(path, "authkey"), []byte("local-test-only"), 0600); err != nil {
			t.Fatal(err)
		}
	}
	cmd := exec.Command(binary, "--ignored", "--nocapture", "--test-threads=1", "embedded_tsnet_quic")
	cmd.Env = append(os.Environ(), "OPENUU_TEST_CONTROL="+control.HTTPTestServer.URL,
		"OPENUU_TSNET_DIR="+filepath.Join(root, "client"))
	cmd.Stdout, cmd.Stderr = os.Stdout, os.Stderr
	if err := cmd.Run(); err != nil {
		t.Fatal(err)
	}
}

func TestEnrollmentRequiresPrivateKeyFile(t *testing.T) {
	dir := t.TempDir()
	if err := os.Chmod(dir, 0700); err != nil {
		t.Fatal(err)
	}
	if _, err := acquire(dir, "http://127.0.0.1:1", "", ""); err == nil || err.Error() != "first enrollment requires authkey in state directory" {
		t.Fatalf("missing key: %v", err)
	}
	path := filepath.Join(dir, "authkey")
	if err := os.WriteFile(path, []byte("invalid"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, 0644); err != nil {
		t.Fatal(err)
	}
	if _, err := acquire(dir, "http://127.0.0.1:1", "", ""); err == nil || err.Error() != "authkey must be a private file (0600)" {
		t.Fatalf("insecure key permissions: %v", err)
	}
}
