package main

import (
	"errors"
	"testing"
	"time"
)

func TestAwaitStartResultReportsImmediateFailure(t *testing.T) {
	// Arrange — bad credentials make lark's Start return a ClientError promptly.
	errCh := make(chan error, 1)
	errCh <- errors.New("99991663: invalid app_secret")

	// Act
	err := awaitStartResult(errCh, time.Second)

	// Assert
	if err == nil {
		t.Fatal("expected the handshake error to surface")
	}
	if err.Error() != "99991663: invalid app_secret" {
		t.Errorf("unexpected: %v", err)
	}
}

func TestAwaitStartResultReportsFailureArrivingWithinWindow(t *testing.T) {
	// Arrange — the error arrives one HTTP round-trip later, not instantly. This
	// is the case the old non-blocking `select ... default` missed entirely.
	errCh := make(chan error, 1)
	go func() {
		time.Sleep(30 * time.Millisecond)
		errCh <- errors.New("handshake rejected")
	}()

	// Act
	err := awaitStartResult(errCh, time.Second)

	// Assert
	if err == nil {
		t.Fatal("expected the delayed handshake error to surface")
	}
}

func TestAwaitStartResultTreatsSilenceAsSuccess(t *testing.T) {
	// Arrange — on success lark's Start blocks forever, so it never sends.
	errCh := make(chan error, 1)

	// Act
	start := time.Now()
	err := awaitStartResult(errCh, 50*time.Millisecond)

	// Assert
	if err != nil {
		t.Errorf("expected success, got %v", err)
	}
	if elapsed := time.Since(start); elapsed < 50*time.Millisecond {
		t.Errorf("returned before the window elapsed: %v", elapsed)
	}
}

func TestAwaitStartResultTreatsNilAsSuccess(t *testing.T) {
	// Arrange
	errCh := make(chan error, 1)
	errCh <- nil

	// Act
	err := awaitStartResult(errCh, time.Second)

	// Assert
	if err != nil {
		t.Errorf("expected success, got %v", err)
	}
}
