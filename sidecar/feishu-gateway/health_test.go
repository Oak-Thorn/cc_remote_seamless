package main

import (
	"testing"
)

func TestObserveLogLineDetectsConnect(t *testing.T) {
	// Arrange / Act
	state, ok := observeLogLine("[Info] connected to wss://open.feishu.cn/x [conn_id=abc]")

	// Assert
	if !ok {
		t.Fatal("expected a state transition")
	}
	if state != wsUp {
		t.Errorf("want wsUp, got %v", state)
	}
}

func TestObserveLogLineDetectsEachFailureSignature(t *testing.T) {
	// Arrange — every way the SDK reports the inbound channel going away.
	lines := []string{
		"[Info] disconnected to wss://open.feishu.cn/x",
		"[Error] receive message failed, err: unexpected EOF",
		"[Error] connection is closed, receive message loop exit",
		"[Error] receive message loop panic, err: runtime error",
	}

	for _, line := range lines {
		// Act
		state, ok := observeLogLine(line)

		// Assert
		if !ok {
			t.Errorf("no transition for %q", line)
			continue
		}
		if state != wsDown {
			t.Errorf("want wsDown for %q, got %v", line, state)
		}
	}
}

func TestObserveLogLineIgnoresNoise(t *testing.T) {
	// Arrange — these must not move the connection state.
	lines := []string{
		"[Debug] ping success",
		"[Info] trying to reconnect: 3",
		"[Warn] ping failed, err: write: broken pipe",
		"[Error] connect failed, err: 1000040346: app_id is invalid",
		"[Info] req path:/x, server time out,requestId:y",
	}

	for _, line := range lines {
		// Act
		_, ok := observeLogLine(line)

		// Assert
		if ok {
			t.Errorf("unexpected transition for %q", line)
		}
	}
}

func TestConnStateTracksTransitions(t *testing.T) {
	// Arrange
	s := &connState{}

	// Assert — a client that never connected must not report healthy.
	if s.isConnected() {
		t.Error("a fresh connState should be disconnected")
	}

	// Act / Assert — up
	s.apply(wsUp)
	if !s.isConnected() {
		t.Error("expected connected after wsUp")
	}

	// Act / Assert — down
	s.apply(wsDown)
	if s.isConnected() {
		t.Error("expected disconnected after wsDown")
	}
}

func TestLoggerFeedsTheObserver(t *testing.T) {
	// Arrange — the logger is the only place WS state is observable, so it must
	// drive the state machine as a side effect of logging.
	s := &connState{}
	logger := newWriterLogger(discardWriter{})
	logger.observe = s.apply

	// Act
	logger.Info(nil, "connected to wss://x", "[conn_id=a]")

	// Assert
	if !s.isConnected() {
		t.Error("logger did not feed the observer")
	}

	// Act
	logger.Error(nil, "receive message failed, err: eof")

	// Assert
	if s.isConnected() {
		t.Error("logger did not propagate the failure")
	}
}

type discardWriter struct{}

func (discardWriter) Write(p []byte) (int, error) { return len(p), nil }
