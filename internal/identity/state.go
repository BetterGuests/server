package identity

import (
	"errors"
	"fmt"
)

// State is a verification session's server-controlled state. Clients never
// send a target state: each route performs one named action, and Transition
// decides whether that action is allowed from the current state.
type State string

const (
	StateNotStarted       State = "not_started"
	StateAwaitingDocument State = "awaiting_document"
	StateDocumentReceived State = "document_received"
	StateProcessing       State = "processing"
	StateManualReview     State = "manual_review"
	StateVerified         State = "verified"
	StateRejected         State = "rejected"
	StateExpired          State = "expired"
	StateCancelled        State = "cancelled"
	StateRevoked          State = "revoked"
)

// Action is something a person, reviewer or the service does to a session.
type Action string

const (
	ActionStart        Action = "start"         // user: consent given, session created
	ActionUpload       Action = "upload"        // user: a document side was accepted
	ActionSubmit       Action = "submit"        // user: all sides uploaded, process now
	ActionProcessed    Action = "processed"     // service: checks done, needs a reviewer
	ActionProcessFail  Action = "process_fail"  // service: unreadable/expired after checks
	ActionApprove      Action = "approve"       // admin
	ActionReject       Action = "reject"        // admin
	ActionRevoke       Action = "revoke"        // admin, on a verified session
	ActionRetry        Action = "retry"         // user: start over after a rejection (appeal)
	ActionCancel       Action = "cancel"        // user
	ActionExpire       Action = "expire"        // service: session or token lifetime passed
	ActionProcessError Action = "process_error" // service: internal failure, fail closed
)

var ErrInvalidTransition = errors.New("that step isn't allowed now")

var transitions = map[State]map[Action]State{
	StateNotStarted:       {ActionStart: StateAwaitingDocument},
	StateAwaitingDocument: {ActionUpload: StateDocumentReceived, ActionCancel: StateCancelled, ActionExpire: StateExpired},
	StateDocumentReceived: {ActionUpload: StateDocumentReceived, ActionSubmit: StateProcessing, ActionCancel: StateCancelled, ActionExpire: StateExpired},
	StateProcessing: {
		ActionProcessed:    StateManualReview,
		ActionProcessFail:  StateRejected,
		ActionProcessError: StateManualReview, // a person looks; never auto-approve on failure
	},
	StateManualReview: {ActionApprove: StateVerified, ActionReject: StateRejected},
	StateVerified:     {ActionRevoke: StateRevoked},
	StateRejected:     {ActionRetry: StateAwaitingDocument},
}

// Transition returns the next state, or ErrInvalidTransition. Nothing but
// ActionApprove (an admin) can ever reach StateVerified.
func Transition(from State, action Action) (State, error) {
	next, ok := transitions[from][action]
	if !ok {
		return from, fmt.Errorf("%w: %s from %s", ErrInvalidTransition, action, from)
	}
	return next, nil
}

// Terminal reports whether a session can no longer change, apart from an
// admin revoking a verified one or a user retrying a rejected one.
func (state State) Terminal() bool {
	switch state {
	case StateVerified, StateRejected, StateExpired, StateCancelled, StateRevoked:
		return true
	}
	return false
}
