package main

import (
	"encoding/json"
	"fmt"
)

// Command - messages FROM Tauri TO Go sidecar
type Command struct {
	Type      string          `json:"type"`
	AppID     string          `json:"app_id,omitempty"`
	AppSecret string          `json:"app_secret,omitempty"`
	ChatID    string          `json:"chat_id,omitempty"`
	Text      string          `json:"text,omitempty"`
	Card      json.RawMessage `json:"card,omitempty"`
}

// Event - messages FROM Go sidecar TO Tauri
type Event struct {
	Type      string `json:"type"`
	ChatID    string `json:"chat_id,omitempty"`
	Text      string `json:"text,omitempty"`
	Sender    string `json:"sender,omitempty"`
	MessageID string `json:"message_id,omitempty"`
	Reason    string `json:"reason,omitempty"`
	Message   string `json:"message,omitempty"`
	// WSConnected is a pointer so `false` reaches the host instead of being
	// elided by omitempty — a dead websocket must not look like a missing field.
	WSConnected *bool `json:"ws_connected,omitempty"`
}

// heartbeatEvent reports the current inbound-websocket liveness. The host uses
// it to decide whether the sidecar still needs respawning: outbound sends go
// over a separate HTTP path and keep succeeding even when inbound is dead, so
// process liveness alone proves nothing.
func heartbeatEvent(s *connState) Event {
	connected := s.isConnected()
	return Event{Type: "heartbeat", WSConnected: &connected}
}

func encodeEvent(e Event) string {
	b, _ := json.Marshal(e)
	return string(b)
}

func decodeCommand(line string) (Command, error) {
	var cmd Command
	err := json.Unmarshal([]byte(line), &cmd)
	if err != nil {
		return cmd, fmt.Errorf("decode command: %w", err)
	}
	return cmd, nil
}
