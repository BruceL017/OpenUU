// Private Headscale enrollment broker. Runs next to the headscale Unix socket.
// The allowlist contains OpenUU Ed25519 public keys, one hex key per line.
package main

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"io"
	"log"
	"net/http"
	"os"
	"os/exec"
	"strings"
	"sync"
	"time"
)

type challenge struct {
	value   string
	expires time.Time
}
type broker struct {
	sync.Mutex
	pending map[string]challenge
	next    map[string]time.Time
	allowed func(string) bool
	issue   func() (string, error)
}

func (b *broker) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	deny := func() { http.Error(w, "not authorized", http.StatusForbidden) }
	id := r.Header.Get("X-OpenUU-Endpoint")
	pub, err := hex.DecodeString(id)
	if err != nil || len(pub) != ed25519.PublicKeySize || !b.allowed(id) {
		deny()
		return
	}
	var sig []byte
	if r.Method == "POST" && r.URL.Path == "/join" {
		sig, err = io.ReadAll(http.MaxBytesReader(w, r.Body, ed25519.SignatureSize))
		if err != nil || len(sig) != ed25519.SignatureSize {
			deny()
			return
		}
	}
	b.Lock()
	now := time.Now()
	if now.Before(b.next[id]) {
		b.Unlock()
		http.Error(w, "retry later", 429)
		return
	}
	switch {
	case r.Method == "GET" && r.URL.Path == "/challenge":
		c := b.pending[id]
		if !now.Before(c.expires) {
			var nonce [32]byte
			rand.Read(nonce[:])
			c = challenge{hex.EncodeToString(nonce[:]), now.Add(time.Minute)}
			b.pending[id] = c
		}
		b.Unlock()
		io.WriteString(w, c.value)
	case r.Method == "POST" && r.URL.Path == "/join":
		c := b.pending[id]
		if !now.Before(c.expires) || !ed25519.Verify(pub, []byte("openuu-headscale-v1:"+id+":"+c.value), sig) {
			b.Unlock()
			deny()
			return
		}
		delete(b.pending, id)
		b.next[id] = now.Add(time.Minute)
		b.Unlock()
		key, err := b.issue()
		if err != nil || key == "" {
			http.Error(w, "enrollment unavailable", 503)
			return
		}
		io.WriteString(w, key)
	default:
		b.Unlock()
		http.NotFound(w, r)
	}
}

func main() {
	b := &broker{pending: map[string]challenge{}, next: map[string]time.Time{}}
	b.allowed = func(id string) bool {
		data, err := os.ReadFile(os.Getenv("ALLOWLIST"))
		if err != nil {
			return false
		}
		for _, line := range strings.Fields(string(data)) {
			if line == id {
				return true
			}
		}
		return false
	}
	b.issue = func() (string, error) {
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		out, err := exec.CommandContext(ctx, "headscale", "-c", os.Getenv("HEADSCALE_CONFIG"), "preauthkeys", "create", "--user", os.Getenv("HEADSCALE_USER_ID"), "--expiration", "2m", "-o", "json").Output()
		if err != nil {
			return "", err
		}
		var result struct {
			Key string `json:"key"`
		}
		err = json.Unmarshal(out, &result)
		return result.Key, err
	}
	server := http.Server{Addr: ":9443", Handler: b, ReadTimeout: 5 * time.Second, WriteTimeout: 12 * time.Second, IdleTimeout: 15 * time.Second, MaxHeaderBytes: 4096}
	log.Fatal(server.ListenAndServeTLS(os.Getenv("TLS_CERT"), os.Getenv("TLS_KEY")))
}
