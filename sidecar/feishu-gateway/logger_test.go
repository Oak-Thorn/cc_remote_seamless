package main

import (
	"bytes"
	"context"
	"strings"
	"testing"
)

func TestLoggerWritesLevelPrefixedLines(t *testing.T) {
	// Arrange
	var buf bytes.Buffer
	logger := newWriterLogger(&buf)
	ctx := context.Background()

	// Act
	logger.Debug(ctx, "d msg")
	logger.Info(ctx, "i msg")
	logger.Warn(ctx, "w msg")
	logger.Error(ctx, "e msg")

	// Assert
	lines := strings.Split(strings.TrimSpace(buf.String()), "\n")
	if len(lines) != 4 {
		t.Fatalf("expected 4 lines, got %d: %q", len(lines), buf.String())
	}
	for i, want := range []string{"[Debug] d msg", "[Info] i msg", "[Warn] w msg", "[Error] e msg"} {
		if lines[i] != want {
			t.Errorf("line %d: want %q, got %q", i, want, lines[i])
		}
	}
}

func TestLoggerJoinsMultipleArgs(t *testing.T) {
	// Arrange
	var buf bytes.Buffer
	logger := newWriterLogger(&buf)

	// Act — the lark ws client passes "<message>", "[conn_id=...]" as two args.
	logger.Info(context.Background(), "connected to wss://example", "[conn_id=abc]")

	// Assert
	got := strings.TrimSpace(buf.String())
	if got != "[Info] connected to wss://example [conn_id=abc]" {
		t.Errorf("unexpected: %q", got)
	}
}

func TestLoggerCollapsesEmbeddedNewlines(t *testing.T) {
	// Arrange — panics arrive with multi-line stack traces; the Tauri side reads
	// stderr line by line, so each log record must stay on one line.
	var buf bytes.Buffer
	logger := newWriterLogger(&buf)

	// Act
	logger.Error(context.Background(), "panic: boom\nstack line 1\nstack line 2")

	// Assert
	if n := strings.Count(strings.TrimSpace(buf.String()), "\n"); n != 0 {
		t.Errorf("expected single line, got %d newlines: %q", n, buf.String())
	}
	if !strings.Contains(buf.String(), "stack line 2") {
		t.Errorf("stack content lost: %q", buf.String())
	}
}
