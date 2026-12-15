package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"tailscale.com/tsnet"
	"tailscale.com/tstest/integration"
	"tailscale.com/tstest/integration/testcontrol"
	"tailscale.com/types/logger"
)

// Test-only child entry point. Production always uses the official service.
func TestHelperProcess(t *testing.T) {
	url := os.Getenv("OU_TEST_CONTROL")
	if !strings.HasPrefix(url, "http://127.0.0.1:") {
		t.SkipNow()
	}
	server := &tsnet.Server{Dir: os.Getenv("OU_TEST_DIR"), Hostname: os.Getenv("OU_TEST_NAME"), ControlURL: url, AuthKey: "local-only", UserLogf: logger.Discard}
	if err := run(server, os.Getenv("OU_TEST_SOCKET"), os.Stdin, os.Stdout); err != nil {
		t.Fatal(err)
	}
}
func TestPlugin(t *testing.T) {
	binary := os.Getenv("OPENUU_TEST_BINARY")
	if binary == "" {
		t.Skip("run scripts/test-tailscale-plugin.sh")
	}
	control := &testcontrol.Server{DERPMap: integration.RunDERPAndSTUN(t, logger.Discard, "127.0.0.1"), Logf: logger.Discard}
	control.HTTPTestServer = httptest.NewServer(control)
	defer control.HTTPTestServer.Close()
	root, err := os.MkdirTemp("/tmp", "ou-")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(root)
	for _, name := range []string{"host", "client"} {
		cmd := exec.Command(os.Args[0], "-test.run=^TestHelperProcess$")
		cmd.Env = append(os.Environ(), "OU_TEST_CONTROL="+control.HTTPTestServer.URL, "OU_TEST_NAME="+name, "OU_TEST_DIR="+t.TempDir(), "OU_TEST_SOCKET="+filepath.Join(root, name))
		cmd.Stderr = os.Stderr
		stdin, _ := cmd.StdinPipe()
		stdout, _ := cmd.StdoutPipe()
		if err := cmd.Start(); err != nil {
			t.Fatal(err)
		}
		defer func() {
			stdin.Close()
			if err := cmd.Wait(); err != nil {
				t.Error(err)
			}
		}()
		ready := make(chan bool, 1)
		go func() {
			defer close(ready)
			scanner := bufio.NewScanner(stdout)
			for scanner.Scan() {
				var msg snapshot
				if json.Unmarshal(scanner.Bytes(), &msg) == nil && msg.BackendState == "Running" {
					select {
					case ready <- true:
					default:
					}
				}
			}
		}()
		select {
		case ok := <-ready:
			if !ok {
				t.Fatal("helper exited early")
			}
		case <-time.After(25 * time.Second):
			t.Fatal("node failed to start")
		}
	}
	cmd := exec.Command(binary, "--ignored", "--nocapture", "--test-threads=1", "plugin_tsnet_quic")
	cmd.Env = append(os.Environ(), fmt.Sprintf("OU_TEST_ROOT=%s", root))
	cmd.Stdout, cmd.Stderr = os.Stdout, os.Stderr
	if err := cmd.Run(); err != nil {
		t.Fatal(err)
	}
}
