//! Input session: the state machine between key events and the text client.
//! It knows nothing about macOS; ime-bridge maps NSEvent to `Key` and applies `Response`.
