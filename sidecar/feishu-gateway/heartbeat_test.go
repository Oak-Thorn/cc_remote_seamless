package main

import (
	"encoding/json"
	"testing"
)

func TestHeartbeatEventCarriesConnectionState(t *testing.T) {
	// Arrange
	s := &connState{}
	s.apply(wsUp)

	// Act
	e := heartbeatEvent(s)

	// Assert
	if e.Type != "heartbeat" {
		t.Errorf("want type heartbeat, got %q", e.Type)
	}
	if e.WSConnected == nil || !*e.WSConnected {
		t.Errorf("want ws_connected=true, got %v", e.WSConnected)
	}
}

func TestHeartbeatReportsDisconnected(t *testing.T) {
	// Arrange — nothing observed yet, so the WS is not known to be up.
	s := &connState{}

	// Act
	e := heartbeatEvent(s)

	// Assert
	if e.WSConnected == nil || *e.WSConnected {
		t.Errorf("want ws_connected=false, got %v", e.WSConnected)
	}
}

func TestHeartbeatSerializesWSConnectedExplicitly(t *testing.T) {
	// Arrange — false must survive the wire; omitempty would erase it and the
	// host would read a dead websocket as "field absent, assume fine".
	s := &connState{}

	// Act
	encoded := encodeEvent(heartbeatEvent(s))

	// Assert
	var decoded map[string]interface{}
	if err := json.Unmarshal([]byte(encoded), &decoded); err != nil {
		t.Fatal(err)
	}
	value, present := decoded["ws_connected"]
	if !present {
		t.Fatalf("ws_connected was dropped from the wire form: %s", encoded)
	}
	if value != false {
		t.Errorf("want false, got %v", value)
	}
}
