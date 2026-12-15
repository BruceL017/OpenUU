package main

import (
	"bytes"
	"crypto/ed25519"
	"encoding/hex"
	"net/http/httptest"
	"testing"
	"time"
)

func TestEnrollment(t *testing.T) {
	pub, priv, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatal(err)
	}
	id := hex.EncodeToString(pub)
	approved := false
	issued := 0
	b := &broker{
		pending: map[string]challenge{}, next: map[string]time.Time{},
		allowed: func(k string) bool { return approved && k == id },
		issue:   func() (string, error) { issued++; return "test-token", nil },
	}
	request := func(method, path string, sig []byte, code int) string {
		t.Helper()
		r := httptest.NewRequest(method, path, bytes.NewReader(sig))
		r.Header.Set("X-OpenUU-Endpoint", id)
		w := httptest.NewRecorder()
		b.ServeHTTP(w, r)
		if w.Code != code || w.Header().Get("Cache-Control") != "no-store" {
			t.Fatalf("%s got %d, expected %d", path, w.Code, code)
		}
		return w.Body.String()
	}
	request("GET", "/challenge", nil, 403)
	approved = true
	proof := func() []byte {
		c := request("GET", "/challenge", nil, 200)
		if len(c) != 64 {
			t.Fatal("bad nonce")
		}
		return ed25519.Sign(priv, []byte("openuu-headscale-v1:"+id+":"+c))
	}
	expired := proof()
	b.pending[id] = challenge{b.pending[id].value, time.Now().Add(-time.Second)}
	request("POST", "/join", expired, 403)
	sig := proof()
	request("POST", "/join", expired, 403)
	request("POST", "/join", sig[:63], 403)
	request("POST", "/join", append(sig, 0), 403)
	approved = false
	request("POST", "/join", sig, 403)
	approved = true
	if request("POST", "/join", sig, 200) != "test-token" {
		t.Fatal("missing token")
	}
	request("POST", "/join", sig, 429)
	delete(b.next, id)
	request("POST", "/join", sig, 403)
	if issued != 1 {
		t.Fatalf("issued %d tokens", issued)
	}
}
