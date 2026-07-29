package main

import (
	"strings"
	"sync"
)

// wsTransition is an observed change in the websocket's liveness.
type wsTransition int

const (
	wsUp wsTransition = iota
	wsDown
)

// Signatures the lark SDK logs when the inbound websocket comes up or goes
// away. The SDK exposes no connection-state API, so its log lines are the only
// observable signal — hence parsing them rather than asking the client.
var (
	upSignatures = []string{
		"connected to ",
	}
	downSignatures = []string{
		"disconnected to ",
		"receive message failed",
		"connection is closed",
		"receive message loop panic",
	}
)

// observeLogLine reports the transition a log line implies, if any.
//
// Lines that describe an attempt rather than an outcome ("trying to reconnect",
// "ping failed", "connect failed") deliberately produce no transition: a failed
// attempt leaves the previous state unchanged, and treating "connect failed" as
// wsDown would mask a still-live connection during a transient error.
func observeLogLine(line string) (wsTransition, bool) {
	// "connect failed" contains neither signature set's substrings by design,
	// but "disconnected to" would match "connected to" — check down first.
	for _, sig := range downSignatures {
		if strings.Contains(line, sig) {
			return wsDown, true
		}
	}
	for _, sig := range upSignatures {
		if strings.Contains(line, sig) {
			return wsUp, true
		}
	}
	return wsUp, false
}

// connState is the sidecar's view of whether the inbound websocket is live.
// It starts disconnected: nothing has been observed yet.
type connState struct {
	mu        sync.Mutex
	connected bool
}

func (s *connState) apply(t wsTransition) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.connected = t == wsUp
}

func (s *connState) isConnected() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.connected
}
