// C ABI bridge from Rust to Apple Foundation Models.
//
// Concurrency design (Swift 6 language mode, complete checking):
// - Nothing non-Sendable crosses into a task. Rust contexts and tokens are
//   `UInt64` values; Rust owns what they refer to and keeps it alive.
// - Swift calls back into Rust through C functions Rust exports
//   (module `AcmeRust`), not through captured function pointers.
// - Shared mutable state is guarded by `OSAllocatedUnfairLock`. Every class
//   that crosses an isolation boundary holds only `let` properties of
//   Sendable types, so the compiler checks it. No `@unchecked`.
// - No blocking in Swift. Results go back through the callbacks.
//
// Foundation is used only where the FoundationModels API forces it: `Date`
// on quota values, read once as epoch seconds.
//
// Ownership rules for the C API:
// - Strings passed into Swift are borrowed for the call only.
// - Strings Swift passes to a Rust callback are borrowed for that call only.
// - Schema and tool-list handles are owned by the caller until passed to a
//   function that consumes them (documented per function).

import AcmeRust
import Foundation  // Only for `Date.timeIntervalSince1970` on quota values.
import FoundationModels
import os

// MARK: - Small helpers

func jsonEscaped(_ s: String) -> String {
    var out = "\""
    for u in s.unicodeScalars {
        switch u {
        case "\"": out += "\\\""
        case "\\": out += "\\\\"
        case "\n": out += "\\n"
        case "\r": out += "\\r"
        case "\t": out += "\\t"
        default:
            if u.value < 0x20 {
                let hex = String(u.value, radix: 16)
                out += "\\u" + String(repeating: "0", count: 4 - hex.count) + hex
            } else {
                out.unicodeScalars.append(u)
            }
        }
    }
    return out + "\""
}

func epoch(_ d: Date?) -> String {
    guard let d else { return "" }
    return String(Int64(d.timeIntervalSince1970.rounded()))
}

func sendText(_ context: UInt64, _ text: String) {
    text.withCString { acme_rs_text(context, $0) }
}

// MARK: - Schemas, built by Rust one node at a time (synchronous calls only)

indirect enum SchemaNode: Sendable {
    case string, integer, number, boolean
    case choices([String])
    case array(SchemaNode)
    case object([Property])

    struct Property: Sendable {
        let name: String
        let description: String?
        let node: SchemaNode
        let optional: Bool
    }
}

final class SchemaBox {
    var node: SchemaNode
    init(_ node: SchemaNode) { self.node = node }
}

func retained(_ node: SchemaNode) -> OpaquePointer {
    OpaquePointer(Unmanaged.passRetained(SchemaBox(node)).toOpaque())
}

func take(_ p: OpaquePointer) -> SchemaNode {
    Unmanaged<SchemaBox>.fromOpaque(UnsafeRawPointer(p)).takeRetainedValue().node
}

/// 0 = string, 1 = integer, 2 = number, 3 = boolean. Returns an owned handle.
@_cdecl("acme_schema_scalar")
public func acme_schema_scalar(_ kind: Int32) -> OpaquePointer {
    switch kind {
    case 1: return retained(.integer)
    case 2: return retained(.number)
    case 3: return retained(.boolean)
    default: return retained(.string)
    }
}

/// A string limited to `count` choices. Returns an owned handle.
@_cdecl("acme_schema_choices")
public func acme_schema_choices(_ choices: UnsafePointer<UnsafePointer<CChar>>, _ count: Int) -> OpaquePointer {
    retained(.choices((0..<count).map { String(cString: choices[$0]) }))
}

/// An array of `item`. Consumes `item`. Returns an owned handle.
@_cdecl("acme_schema_array")
public func acme_schema_array(_ item: OpaquePointer) -> OpaquePointer {
    retained(.array(take(item)))
}

/// An empty object. Returns an owned handle.
@_cdecl("acme_schema_object")
public func acme_schema_object() -> OpaquePointer {
    retained(.object([]))
}

/// Adds a property to an object. Consumes `child`; does not consume `object`.
@_cdecl("acme_schema_object_add")
public func acme_schema_object_add(
    _ object: OpaquePointer,
    _ name: UnsafePointer<CChar>,
    _ description: UnsafePointer<CChar>?,
    _ child: OpaquePointer,
    _ optional: Bool
) {
    let box = Unmanaged<SchemaBox>.fromOpaque(UnsafeRawPointer(object)).takeUnretainedValue()
    let node = take(child)
    if case .object(var props) = box.node {
        props.append(.init(name: String(cString: name), description: description.map { String(cString: $0) },
                           node: node, optional: optional))
        box.node = .object(props)
    }
}

/// Releases a schema handle that was not consumed.
@_cdecl("acme_schema_free")
public func acme_schema_free(_ p: OpaquePointer) {
    Unmanaged<SchemaBox>.fromOpaque(UnsafeRawPointer(p)).release()
}

func dynamic(_ node: SchemaNode, name: String, description: String?) -> DynamicGenerationSchema {
    switch node {
    case .string: return DynamicGenerationSchema(type: String.self)
    case .integer: return DynamicGenerationSchema(type: Int.self)
    case .number: return DynamicGenerationSchema(type: Double.self)
    case .boolean: return DynamicGenerationSchema(type: Bool.self)
    case .choices(let c): return DynamicGenerationSchema(name: name, description: description, anyOf: c)
    case .array(let item): return DynamicGenerationSchema(arrayOf: dynamic(item, name: name + "_item", description: nil))
    case .object(let props):
        let properties = props.map { p in
            DynamicGenerationSchema.Property(
                name: p.name,
                description: p.description,
                schema: dynamic(p.node, name: name + "_" + p.name, description: p.description),
                isOptional: p.optional
            )
        }
        return DynamicGenerationSchema(name: name, description: description, properties: properties)
    }
}

// MARK: - Tool lists (synchronous calls only)

struct ToolSpec: Sendable {
    let name: String
    let description: String
    let parameters: SchemaNode
}

final class ToolList {
    var specs: [ToolSpec] = []
}

/// Returns an owned, empty tool list.
@_cdecl("acme_tools_new")
public func acme_tools_new() -> OpaquePointer {
    OpaquePointer(Unmanaged.passRetained(ToolList()).toOpaque())
}

/// Adds a tool. Consumes `parameters` (an object schema); does not consume `list`.
@_cdecl("acme_tools_add")
public func acme_tools_add(
    _ list: OpaquePointer,
    _ name: UnsafePointer<CChar>,
    _ description: UnsafePointer<CChar>,
    _ parameters: OpaquePointer
) {
    let l = Unmanaged<ToolList>.fromOpaque(UnsafeRawPointer(list)).takeUnretainedValue()
    l.specs.append(ToolSpec(name: String(cString: name), description: String(cString: description),
                            parameters: take(parameters)))
}

/// Releases a tool list that was not consumed.
@_cdecl("acme_tools_free")
public func acme_tools_free(_ list: OpaquePointer) {
    Unmanaged<ToolList>.fromOpaque(UnsafeRawPointer(list)).release()
}

// MARK: - Tool calls

/// Tool calls waiting for Rust, by token.
final class PendingCalls: Sendable {
    private struct State {
        var next: UInt64 = 1
        var waiting: [UInt64: CheckedContinuation<String, Never>] = [:]
    }

    private let state = OSAllocatedUnfairLock(initialState: State())

    func add(_ c: CheckedContinuation<String, Never>) -> UInt64 {
        state.withLock { s in
            let token = s.next
            s.next &+= 1
            s.waiting[token] = c
            return token
        }
    }

    func take(_ token: UInt64) -> CheckedContinuation<String, Never>? {
        state.withLock { $0.waiting.removeValue(forKey: token) }
    }
}

let pendingCalls = PendingCalls()

/// Guards the Rust tool context of one session. A call starts under the lock;
/// `acme_fm_session_destroy` closes the gate under the same lock, so after it
/// returns no call is starting and none will start. Rust keeps its context
/// alive until every started call has completed.
final class ToolGate: Sendable {
    let closed = OSAllocatedUnfairLock(initialState: false)
}

struct BridgeTool: Tool {
    typealias Arguments = GeneratedContent
    typealias Output = String

    let name: String
    let description: String
    let parameters: GenerationSchema
    let context: UInt64
    let gate: ToolGate

    @concurrent func call(arguments: GeneratedContent) async throws -> String {
        let json = arguments.jsonString
        return await withCheckedContinuation { continuation in
            let token = pendingCalls.add(continuation)
            let started = gate.closed.withLock { closed -> Bool in
                if closed { return false }
                name.withCString { n in json.withCString { a in acme_rs_tool_call(context, n, a, token) } }
                return true
            }
            if !started {
                pendingCalls.take(token)?.resume(returning: "error: session closed")
            }
        }
    }
}

/// Finishes a tool call. `token` comes from `acme_rs_tool_call`; call this once.
@_cdecl("acme_tool_complete")
public func acme_tool_complete(_ token: UInt64, _ text: UnsafePointer<CChar>) {
    pendingCalls.take(token)?.resume(returning: String(cString: text))
}

// MARK: - Sessions

final class BridgeSession: Sendable {
    let session: LanguageModelSession
    let gate: ToolGate
    let isOnDevice: Bool
    let task = OSAllocatedUnfairLock<Task<Void, Never>?>(initialState: nil)

    init(session: LanguageModelSession, gate: ToolGate, isOnDevice: Bool) {
        self.session = session
        self.gate = gate
        self.isOnDevice = isOnDevice
    }
}

func box(_ handle: OpaquePointer) -> BridgeSession {
    Unmanaged<BridgeSession>.fromOpaque(UnsafeRawPointer(handle)).takeUnretainedValue()
}

/// Encodes an error as "kind|reset-epoch-seconds|message" so Rust can act on it.
/// Kinds: cancelled, context, refusal, guardrail, quota, rate_limited, network, unavailable, other.
func describe(_ error: any Error) -> String {
    if error is CancellationError { return "cancelled||cancelled" }
    let message = String(describing: error)
    if #available(macOS 27.0, *) {
        if let e = error as? PrivateCloudComputeLanguageModel.Error {
            switch e {
            case .quotaLimitReached(let q): return "quota|\(epoch(q.resetDate))|\(message)"
            case .networkFailure: return "network||\(message)"
            case .serviceUnavailable: return "unavailable||\(message)"
            @unknown default: return "other||\(message)"
            }
        }
        if let e = error as? LanguageModelError {
            switch e {
            case .contextSizeExceeded: return "context||\(message)"
            case .rateLimited(let r): return "rate_limited|\(epoch(r.resetDate))|\(message)"
            case .guardrailViolation: return "guardrail||\(message)"
            case .refusal: return "refusal||\(message)"
            default: return "other||\(message)"
            }
        }
    }
    // Some context-window errors come from types that are not public (for
    // example an `inferenceFailed` error during a tool call). Recognize them
    // by their text.
    if message.contains("context window") || message.contains("maximum allowed is") {
        return "context||\(message)"
    }
    if let e = error as? LanguageModelSession.GenerationError {
        switch e {
        case .exceededContextWindowSize: return "context||\(message)"
        case .guardrailViolation: return "guardrail||\(message)"
        case .refusal: return "refusal||\(message)"
        case .rateLimited: return "rate_limited||\(message)"
        default: return "other||\(message)"
        }
    }
    return "other||\(message)"
}

/// Model ids: "on-device" and "pcc" (Private Cloud Compute, macOS 27+).
/// Consumes `tools`. On failure returns NULL and sends the reason to
/// `acme_rs_text(errorContext, ...)`.
@_cdecl("acme_fm_session_create")
public func acme_fm_session_create(
    _ model: UnsafePointer<CChar>,
    _ instructions: UnsafePointer<CChar>,
    _ tools: OpaquePointer,
    _ toolContext: UInt64,
    _ errorContext: UInt64
) -> OpaquePointer? {
    let list = Unmanaged<ToolList>.fromOpaque(UnsafeRawPointer(tools)).takeRetainedValue()
    let gate = ToolGate()
    do {
        let tools: [any Tool] = try list.specs.map { spec in
            let root = dynamic(spec.parameters, name: spec.name + "_args", description: nil)
            return BridgeTool(name: spec.name, description: spec.description,
                              parameters: try GenerationSchema(root: root, dependencies: []),
                              context: toolContext, gate: gate)
        }
        let text = String(cString: instructions)
        let modelName = String(cString: model)
        let session: LanguageModelSession
        switch modelName {
        case "on-device":
            session = LanguageModelSession(tools: tools, instructions: text)
        case "pcc":
            guard #available(macOS 27.0, *) else {
                sendText(errorContext, "unavailable||Private Cloud Compute needs macOS 27 or later")
                return nil
            }
            session = LanguageModelSession(model: PrivateCloudComputeLanguageModel(), tools: tools, instructions: text)
        default:
            sendText(errorContext, "other||unknown model " + modelName)
            return nil
        }
        let b = BridgeSession(session: session, gate: gate, isOnDevice: modelName == "on-device")
        return OpaquePointer(Unmanaged.passRetained(b).toOpaque())
    } catch {
        sendText(errorContext, describe(error))
        return nil
    }
}

/// Starts a response and returns at once. Streams text deltas to
/// `acme_rs_chunk(context, ...)`, then calls `acme_rs_done(context, ...)` once.
@_cdecl("acme_fm_session_respond")
public func acme_fm_session_respond(_ handle: OpaquePointer, _ prompt: UnsafePointer<CChar>, _ context: UInt64) {
    let b = box(handle)
    let text = String(cString: prompt)
    let task = Task {
        var emitted = ""
        do {
            for try await snapshot in b.session.streamResponse(to: text) {
                let full = snapshot.content
                if full.hasPrefix(emitted) {
                    let delta = String(full.dropFirst(emitted.count))
                    if !delta.isEmpty {
                        delta.withCString { acme_rs_chunk(context, $0) }
                    }
                }
                emitted = full
            }
            b.task.withLock { $0 = nil }
            emitted.withCString { acme_rs_done(context, $0, nil) }
        } catch {
            b.task.withLock { $0 = nil }
            describe(error).withCString { acme_rs_done(context, nil, $0) }
        }
    }
    b.task.withLock { $0 = task }
}

@_cdecl("acme_fm_session_cancel")
public func acme_fm_session_cancel(_ handle: OpaquePointer) {
    box(handle).task.withLock { $0?.cancel() }
}

/// Releases the session. After this returns, no new tool call starts.
@_cdecl("acme_fm_session_destroy")
public func acme_fm_session_destroy(_ handle: OpaquePointer) {
    let b = box(handle)
    b.task.withLock { $0?.cancel() }
    b.gate.closed.withLock { $0 = true }
    Unmanaged<BridgeSession>.fromOpaque(UnsafeRawPointer(handle)).release()
}

/// Sends a JSON object of token usage to `acme_rs_text(context, ...)`
/// ("{}" when the OS cannot report it).
@_cdecl("acme_fm_session_usage")
public func acme_fm_session_usage(_ handle: OpaquePointer, _ context: UInt64) {
    let b = box(handle)
    Task {
        var fields: [String] = []
        if #available(macOS 27.0, *) {
            let u = b.session.usage
            fields.append("\"inputTokens\":\(u.input.totalTokenCount)")
            fields.append("\"cachedTokens\":\(u.input.cachedTokenCount)")
            fields.append("\"outputTokens\":\(u.output.totalTokenCount)")
            fields.append("\"reasoningTokens\":\(u.output.reasoningTokenCount)")
        }
        if b.isOnDevice, #available(macOS 26.4, *) {
            if let used = try? await SystemLanguageModel.default.tokenCount(for: b.session.transcript) {
                fields.append("\"contextUsed\":\(used)")
            }
        }
        sendText(context, "{" + fields.joined(separator: ",") + "}")
    }
}

// MARK: - Models and quota

/// Sends a JSON array describing every model to `acme_rs_text(context, ...)`:
/// availability, context size, and quota. Reset times are epoch seconds.
@_cdecl("acme_fm_models")
public func acme_fm_models(_ context: UInt64) {
    Task {
        var items: [String] = []
        let system = SystemLanguageModel.default
        switch system.availability {
        case .available:
            items.append("{\"id\":\"on-device\",\"available\":true,\"contextSize\":\(system.contextSize),\"quota\":{\"status\":\"unlimited\"}}")
        case .unavailable(let r):
            items.append("{\"id\":\"on-device\",\"available\":false,\"reason\":\(jsonEscaped("\(r)")),\"quota\":{\"status\":\"unlimited\"}}")
        }
        if #available(macOS 27.0, *) {
            let model = PrivateCloudComputeLanguageModel()
            var fields: [String] = ["\"id\":\"pcc\""]
            switch model.availability {
            case .available:
                fields.append("\"available\":true")
                if let size = try? await model.contextSize {
                    fields.append("\"contextSize\":\(size)")
                }
            case .unavailable(let r):
                fields.append("\"available\":false")
                fields.append("\"reason\":\(jsonEscaped("\(r)"))")
            }
            let usage = model.quotaUsage
            let status: String
            switch usage.status {
            case .belowLimit(let b): status = b.isApproachingLimit ? "approaching_limit" : "below_limit"
            case .limitReached: status = "limit_reached"
            @unknown default: status = "unknown"
            }
            var quota = ["\"status\":\"\(status)\"", "\"canRequestIncrease\":\(usage.limitIncreaseSuggestion != nil)"]
            let reset = epoch(usage.resetDate)
            if !reset.isEmpty { quota.append("\"resetEpoch\":\(reset)") }
            fields.append("\"quota\":{" + quota.joined(separator: ",") + "}")
            items.append("{" + fields.joined(separator: ",") + "}")
        } else {
            items.append("{\"id\":\"pcc\",\"available\":false,\"reason\":\"needs macOS 27\",\"quota\":{\"status\":\"unknown\"}}")
        }
        sendText(context, "[" + items.joined(separator: ",") + "]")
    }
}

/// 0 = available, 1 = device not eligible, 2 = Apple Intelligence off, 3 = model not ready, 4 = unknown.
@_cdecl("acme_fm_availability")
public func acme_fm_availability() -> Int32 {
    switch SystemLanguageModel.default.availability {
    case .available: return 0
    case .unavailable(.deviceNotEligible): return 1
    case .unavailable(.appleIntelligenceNotEnabled): return 2
    case .unavailable(.modelNotReady): return 3
    default: return 4
    }
}

/// Shows Apple's request for a higher Private Cloud Compute limit, when offered.
/// Returns 1 when a suggestion was shown, 0 otherwise.
@_cdecl("acme_fm_pcc_request_increase")
public func acme_fm_pcc_request_increase() -> Int32 {
    guard #available(macOS 27.0, *) else { return 0 }
    guard let s = PrivateCloudComputeLanguageModel().quotaUsage.limitIncreaseSuggestion else { return 0 }
    Task { @MainActor in s.show() }
    return 1
}
