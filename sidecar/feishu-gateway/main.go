package main

import (
	"bufio"
	"fmt"
	"os"
	"sync"
	"time"
)

// How often to report inbound-websocket liveness to the host. Well under the
// host's staleness threshold so a single dropped tick is not mistaken for a
// dead sidecar.
const heartbeatInterval = 20 * time.Second

// emitMu serializes stdout writes: the heartbeat ticker runs concurrently with
// the command loop, and two interleaved Fprintln calls would corrupt the
// line-oriented protocol.
var emitMu sync.Mutex

func main() {
	var client *FeishuClient
	// Guards client against the heartbeat goroutine reading it mid-assignment.
	var clientMu sync.Mutex

	go func() {
		for range time.Tick(heartbeatInterval) {
			clientMu.Lock()
			c := client
			clientMu.Unlock()
			if c == nil {
				continue
			}
			emitEvent(heartbeatEvent(c.ConnState()))
		}
	}()

	scanner := bufio.NewScanner(os.Stdin)

	for scanner.Scan() {
		line := scanner.Text()
		cmd, err := decodeCommand(line)
		if err != nil {
			emitEvent(Event{Type: "error", Message: err.Error()})
			continue
		}

		switch cmd.Type {
		case "connect":
			c := NewFeishuClient(cmd.AppID, cmd.AppSecret, func(chatID, text, sender, messageID string) {
				emitEvent(Event{
					Type:      "message_received",
					ChatID:    chatID,
					Text:      text,
					Sender:    sender,
					MessageID: messageID,
				})
			})
			clientMu.Lock()
			client = c
			clientMu.Unlock()
			if err := c.Connect(); err != nil {
				emitEvent(Event{Type: "error", Message: err.Error()})
			} else {
				emitEvent(Event{Type: "connected"})
			}

		case "send_text":
			c := currentClient(&clientMu, &client)
			if c == nil {
				emitEvent(Event{Type: "error", Message: "not connected"})
				continue
			}
			if err := c.SendText(cmd.ChatID, cmd.Text); err != nil {
				emitEvent(Event{Type: "error", Message: err.Error()})
			}

		case "send_card":
			c := currentClient(&clientMu, &client)
			if c == nil {
				emitEvent(Event{Type: "error", Message: "not connected"})
				continue
			}
			if err := c.SendCard(cmd.ChatID, string(cmd.Card)); err != nil {
				emitEvent(Event{Type: "error", Message: err.Error()})
			}

		case "disconnect":
			clientMu.Lock()
			c := client
			client = nil
			clientMu.Unlock()
			if c != nil {
				c.Disconnect()
			}
			emitEvent(Event{Type: "disconnected", Reason: "requested"})

		default:
			emitEvent(Event{Type: "error", Message: fmt.Sprintf("unknown command: %s", cmd.Type)})
		}
	}
}

func emitEvent(e Event) {
	emitMu.Lock()
	defer emitMu.Unlock()
	fmt.Println(encodeEvent(e))
}

// currentClient reads the shared client under its mutex.
func currentClient(mu *sync.Mutex, client **FeishuClient) *FeishuClient {
	mu.Lock()
	defer mu.Unlock()
	return *client
}
