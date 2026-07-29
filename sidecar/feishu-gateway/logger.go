package main

import (
	"context"
	"fmt"
	"io"
	"strings"
	"sync"
)

// writerLogger implements larkcore.Logger against an arbitrary writer.
//
// The SDK's default logger writes to stdout, which is the JSON protocol channel
// the Tauri side parses — so its diagnostics (connect / reconnect / read
// failures) were both unparseable there and silently discarded. Routing them to
// stderr instead keeps the protocol clean and lets the host forward them into
// the app log.
type writerLogger struct {
	mu sync.Mutex
	w  io.Writer
	// observe, when set, receives the websocket transition each line implies.
	// The SDK has no connection-state API, so logging is the only hook.
	observe func(wsTransition)
}

func newWriterLogger(w io.Writer) *writerLogger {
	return &writerLogger{w: w}
}

func (l *writerLogger) Debug(_ context.Context, args ...interface{}) { l.log("Debug", args) }
func (l *writerLogger) Info(_ context.Context, args ...interface{})  { l.log("Info", args) }
func (l *writerLogger) Warn(_ context.Context, args ...interface{})  { l.log("Warn", args) }
func (l *writerLogger) Error(_ context.Context, args ...interface{}) { l.log("Error", args) }

// log emits exactly one line per record. Embedded newlines (panic stacks) are
// escaped so the host's line-oriented reader never splits one record into many.
func (l *writerLogger) log(level string, args []interface{}) {
	parts := make([]string, len(args))
	for i, a := range args {
		parts[i] = fmt.Sprintf("%v", a)
	}
	msg := strings.ReplaceAll(strings.Join(parts, " "), "\n", "\\n")

	if l.observe != nil {
		if transition, ok := observeLogLine(msg); ok {
			l.observe(transition)
		}
	}

	l.mu.Lock()
	defer l.mu.Unlock()
	fmt.Fprintf(l.w, "[%s] %s\n", level, msg)
}
