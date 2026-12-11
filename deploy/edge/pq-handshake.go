// Command pq-handshake reports the TLS key-exchange group a live endpoint
// negotiates, and exits non-zero when it is not the group asked for.
//
// It exists so the edge's hybrid post-quantum default is enforced by a job
// instead of a runbook step: an image that quietly falls back to X25519 fails
// here. The client is Go's own crypto/tls, which prefers X25519MLKEM768 from
// Go 1.24 and reports the negotiated group from Go 1.25 in
// ConnectionState.CurveID.
//
// Usage:
//
//	go run deploy/edge/pq-handshake.go -addr localhost:18443
//	go run deploy/edge/pq-handshake.go -addr localhost:18443 -curve X25519 -want X25519
package main

import (
	"crypto/tls"
	"flag"
	"fmt"
	"net"
	"os"
	"time"
)

func main() {
	addr := flag.String("addr", "localhost:18443", "host:port to dial")
	serverName := flag.String("servername", "localhost", "SNI name to send")
	want := flag.String("want", "X25519MLKEM768", "required key-exchange group")
	curve := flag.String("curve", "", "restrict the client to one group (X25519 checks the fallback)")
	wait := flag.Duration("wait", 60*time.Second, "how long to retry while the server starts")
	flag.Parse()

	config := &tls.Config{
		ServerName: *serverName,
		MinVersion: tls.VersionTLS13,
		// The endpoint is a locally built container using Caddy's internal CA.
		// This probe reports the negotiated group; identity is not its subject.
		InsecureSkipVerify: true,
	}
	switch *curve {
	case "":
		// Offer the hybrid group explicitly instead of inheriting the
		// toolchain's compatibility defaults, which follow the module's go
		// directive. The probe measures the server's preference; the client
		// list must not depend on where the file is run from.
		config.CurvePreferences = []tls.CurveID{
			tls.X25519MLKEM768, tls.X25519, tls.CurveP256,
		}
	case "X25519":
		config.CurvePreferences = []tls.CurveID{tls.X25519}
	default:
		fail("unknown -curve %q: only X25519 is recognised", *curve)
	}

	deadline := time.Now().Add(*wait)
	var lastErr error
	for {
		state, err := handshake(*addr, config)
		if err == nil {
			fmt.Printf("version=%s cipher=%s group=%s\n",
				tls.VersionName(state.Version),
				tls.CipherSuiteName(state.CipherSuite),
				state.CurveID,
			)
			if state.CurveID.String() != *want {
				fail("negotiated %s, want %s", state.CurveID, *want)
			}
			return
		}
		lastErr = err
		if time.Now().After(deadline) {
			fail("no handshake within %s: %v", *wait, lastErr)
		}
		time.Sleep(500 * time.Millisecond)
	}
}

func handshake(addr string, config *tls.Config) (tls.ConnectionState, error) {
	dialer := &net.Dialer{Timeout: 5 * time.Second}
	conn, err := tls.DialWithDialer(dialer, "tcp", addr, config)
	if err != nil {
		return tls.ConnectionState{}, err
	}
	defer conn.Close()
	return conn.ConnectionState(), nil
}

func fail(format string, args ...any) {
	fmt.Fprintf(os.Stderr, "pq-handshake: "+format+"\n", args...)
	os.Exit(1)
}
