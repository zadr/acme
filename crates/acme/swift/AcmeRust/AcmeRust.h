// Functions the Rust side of acme exports for the Swift bridge to call.
// Every context and token is an opaque 64-bit value owned by Rust.
#pragma once
#include <stdint.h>

/// A tool call. Rust must call `acme_tool_complete(token, text)` exactly once.
void acme_rs_tool_call(uint64_t context, const char *_Nonnull name, const char *_Nonnull arguments, uint64_t token);

/// A piece of streamed response text.
void acme_rs_chunk(uint64_t context, const char *_Nonnull text);

/// End of a response: the full text, or an error. Called exactly once per response.
void acme_rs_done(uint64_t context, const char *_Nullable text, const char *_Nullable error);

/// A one-shot text result (model report, usage, or a session creation error).
void acme_rs_text(uint64_t context, const char *_Nonnull text);
