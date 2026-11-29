// AgentClient.swift — Unix-socket NDJSON JSON-RPC client for hagibis-agent.
//
// The GUI is a pure client: all engine state lives in the per-user agent
// (~/Library/Application Support/override-hub/agent.sock). Wire frames and
// payload shapes mirror docs/protocol.md / src/protocol.rs; unknown fields
// and unknown events are ignored so a newer agent never breaks this client.
//
// Threading: every socket operation runs on one dedicated serial queue;
// all callbacks are delivered on the main queue.

import Foundation
import Network

// MARK: - JSON value (lossless Codable passthrough)

indirect enum JSONValue {
    case null
    case bool(Bool)
    case signed(Int64)
    case unsigned(UInt64)
    case floating(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])
}

extension JSONValue: Codable {
    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if c.decodeNil() { self = .null }
        else if let b = try? c.decode(Bool.self) { self = .bool(b) }
        else if let i = try? c.decode(Int64.self) { self = .signed(i) }
        else if let u = try? c.decode(UInt64.self) { self = .unsigned(u) }
        else if let d = try? c.decode(Double.self) { self = .floating(d) }
        else if let s = try? c.decode(String.self) { self = .string(s) }
        else if let a = try? c.decode([JSONValue].self) { self = .array(a) }
        else if let o = try? c.decode([String: JSONValue].self) { self = .object(o) }
        else { throw DecodingError.dataCorruptedError(in: c, debugDescription: "unsupported JSON value") }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .null:       try c.encodeNil()
        case .bool(let v):    try c.encode(v)
        case .signed(let v): try c.encode(v)
        case .unsigned(let v): try c.encode(v)
        case .floating(let v): try c.encode(v)
        case .string(let v):  try c.encode(v)
        case .array(let v):   try c.encode(v)
        case .object(let v):  try c.encode(v)
        }
    }

    init(any: Any) {
        switch any {
        case is NSNull: self = .null
        case let v as JSONValue: self = v
        case let v as Bool: self = .bool(v)
        case let v as String: self = .string(v)
        case let v as Int: self = .signed(Int64(v))
        case let v as Int8: self = .signed(Int64(v))
        case let v as Int16: self = .signed(Int64(v))
        case let v as Int32: self = .signed(Int64(v))
        case let v as Int64: self = .signed(v)
        case let v as UInt: self = .unsigned(UInt64(v))
        case let v as UInt8: self = .unsigned(UInt64(v))
        case let v as UInt16: self = .unsigned(UInt64(v))
        case let v as UInt32: self = .unsigned(UInt64(v))
        case let v as UInt64: self = .unsigned(v)
        case let v as Float: self = .floating(Double(v))
        case let v as Double: self = .floating(v)
        case let v as NSNumber:
            // NSNumber bridges both sides on Darwin: split bool from number.
            if CFGetTypeID(v) == CFBooleanGetTypeID() { self = .bool(v.boolValue) }
            else if CFNumberIsFloatType(v) { self = .floating(v.doubleValue) }
            else if v.int64Value < 0 { self = .signed(v.int64Value) }
            else { self = .unsigned(v.uint64Value) }
        case let v as [Any]: self = .array(v.map(JSONValue.init(any:)))
        case let v as [String: Any]: self = .object(v.mapValues(JSONValue.init(any:)))
        default: self = .null
        }
    }

    var anyValue: Any {
        switch self {
        case .null: return NSNull()
        case .bool(let v): return v
        case .signed(let v): return v
        case .unsigned(let v): return v
        case .floating(let v): return v
        case .string(let v): return v
        case .array(let v): return v.map { $0.anyValue }
        case .object(let v): return v.mapValues { $0.anyValue }
        }
    }

    var dictValue: [String: JSONValue]? { if case .object(let o) = self { return o }; return nil }
    var stringValue: String? { if case .string(let s) = self { return s }; return nil }
    var boolValue: Bool? { if case .bool(let b) = self { return b }; return nil }
    var uintValue: UInt64? {
        switch self { case .signed(let v) where v >= 0: return UInt64(v); case .unsigned(let v): return v; default: return nil }
    }

    var asConfig: [String: Any] { if case .object(let o) = self { return o.mapValues { $0.anyValue } }; return [:] }

    static func decode<T: Decodable>(_ value: JSONValue, as type: T.Type) -> T? {
        guard let data = try? JSONEncoder().encode(value) else { return nil }
        return try? JSONDecoder().decode(type, from: data)
    }
}

// Config values arrive as Any after the lossless JSONValue bridge. Keep
// numeric reads checked so an unexpected representation cannot wrap or round.
func exactIntValue(_ value: Any?) -> Int? {
    guard let value else { return nil }
    switch value {
        case let v as Int: return v
        case let v as Int8: return Int(v)
        case let v as Int16: return Int(v)
        case let v as Int32: return Int(v)
        case let v as Int64: return Int(exactly: v)
        case let v as UInt: return Int(exactly: v)
        case let v as UInt8: return Int(v)
        case let v as UInt16: return Int(v)
        case let v as UInt32: return Int(exactly: v)
        case let v as UInt64: return Int(exactly: v)
        case let v as Float: return Int(exactly: v)
        case let v as Double: return Int(exactly: v)
        case let v as NSNumber:
            guard CFGetTypeID(v) != CFBooleanGetTypeID() else { return nil }
            return CFNumberIsFloatType(v) ? Int(exactly: v.doubleValue) : Int(exactly: v.int64Value)
    default: return nil
    }
}

func exactUInt8Value(_ value: Any?) -> UInt8? {
    guard let value else { return nil }
    switch value {
        case let v as UInt8: return v
        case let v as UInt64: return UInt8(exactly: v)
        case let v as Int64: return UInt8(exactly: v)
        case let v as Int: return UInt8(exactly: v)
        case let v as Double: return UInt8(exactly: v)
        case let v as Float: return UInt8(exactly: v)
    default: return exactIntValue(value).flatMap(UInt8.init(exactly:))
    }
}

func exactDoubleValue(_ value: Any?) -> Double? {
    guard let value else { return nil }
    switch value {
        case let v as Double: return v.isFinite ? v : nil
        case let v as Float: return Double(v)
        case let v as Int64: return Double(exactly: v)
        case let v as UInt64: return Double(exactly: v)
        case let v as Int: return Double(exactly: v)
        case let v as UInt: return Double(exactly: v)
        case let v as NSNumber:
            guard CFGetTypeID(v) != CFBooleanGetTypeID() else { return nil }
            let result = v.doubleValue
            return result.isFinite ? result : nil
    default: return nil
    }
}

// MARK: - Protocol frames (see docs/protocol.md)

/// RPC methods — send-side only (the agent never asks the GUI anything), but
/// serialized exactly like serde's externally-tagged Rust enum: unit cases
/// are plain PascalCase strings, data cases are single-key objects whose
/// inner keys are the Rust field names.
enum AgentMethod {
    case hello(version: String)
    case engineStart
    case engineStop
    case engineStatus
    case configGet
    case configSave(json: JSONValue)
    case configReload
    case logTail(follow: Bool)
    case tccStatus
    case tccTriggerPrompt(which: String)
    case deviceDiscover(vid: UInt16, pid: UInt16, usagePage: UInt16, usage: UInt16, index: UInt32)
    case trustList
    case trustPin(deviceId: String, leaseToken: String)
    case trustBlock(deviceId: String, leaseToken: String)

    var requestJSON: JSONValue {
        switch self {
        case .hello(let v):
            return .object(["Hello": .object(["version": .string(v)])])
        case .engineStart:  return .string("EngineStart")
        case .engineStop:   return .string("EngineStop")
        case .engineStatus: return .string("EngineStatus")
        case .configGet:    return .string("ConfigGet")
        case .configSave(let j):
            return .object(["ConfigSave": .object(["json": j])])
        case .configReload: return .string("ConfigReload")
        case .logTail(let f):
            return .object(["LogTail": .object(["follow": .bool(f)])])
        case .tccStatus:    return .string("TccStatus")
        case .tccTriggerPrompt(let w):
            return .object(["TccTriggerPrompt": .object(["which": .string(w)])])
        case .deviceDiscover(let vid, let pid, let up, let u, let index):
            return .object(["DeviceDiscover": .object([
                "selector": .object([
                    "vid": .unsigned(UInt64(vid)),
                    "pid": .unsigned(UInt64(pid)),
                    "usage_page": .unsigned(UInt64(up)),
                    "usage": .unsigned(UInt64(u)),
                ]),
                "index": .unsigned(UInt64(index)),
            ])])
        case .trustList:    return .string("TrustList")
        case .trustPin(let deviceId, let leaseToken):
            return .object(["TrustPin": .object([
                "device_id": .string(deviceId),
                "lease_token": .string(leaseToken),
            ])])
        case .trustBlock(let deviceId, let leaseToken):
            return .object(["TrustBlock": .object([
                "device_id": .string(deviceId),
                "lease_token": .string(leaseToken),
            ])])
        }
    }
}

enum AgentEvent: String {
    case engineStateChanged = "EngineStateChanged"
    case deviceAttached     = "DeviceAttached"
    case deviceSeized       = "DeviceSeized"
    case deviceRejected     = "DeviceRejected"
    case tccDenied          = "TccDenied"
    case configReloaded     = "ConfigReloaded"
    case trustPinRequest    = "TrustPinRequest"
    case logLine            = "LogLine"
}

// Result / payload types (Rust snake_case field names map 1:1).

struct HelloResult: Decodable { let version: String; let agent: String? }
struct EngineStatusResult: Decodable { let state: String; let devices: [String]? }
struct EngineStatePayload: Decodable { let state: String }
struct ConfigSaveResult: Decodable { let path: String }
struct LogTailResult: Decodable { let lines: [String] }
struct LogLinePayload: Decodable { let level: String; let line: String }
struct TccEntry: Decodable { let name: String; let granted: Bool; let detail: String? }
struct TccStatusResult: Decodable { let entries: [TccEntry] }
struct TccDeniedPayload: Decodable { let which: String }
struct DeviceIdPayload: Decodable { let device_id: String }
struct TrustPinRequestPayload: Decodable { let device_id: String; let name: String }
struct DeviceRejectedPayload: Decodable { let device_id: String; let reason: String? }

struct RpcError: Error, Codable { let code: Int64; let msg: String }
extension RpcError: CustomStringConvertible { var description: String { "rpc error \(code): \(msg)" } }

enum AgentError: Error {
    case notConnected
    case dropped
    case timeout
    case encodingFailed
    case sendFailed
    case server(RpcError)

    var message: String {
        switch self {
        case .notConnected: return "the override-hub agent is not reachable"
        case .dropped:      return "the connection to the agent was lost"
        case .timeout:      return "the agent did not answer in time"
        case .encodingFailed: return "the agent request could not be encoded"
        case .sendFailed: return "the request could not be sent to the agent"
        case .server(let e): return e.msg
        }
    }
}

// MARK: - Client

final class AgentClient {
    enum State { case offline, connecting, ready }

    let socketPath: String
    var onEvent: ((AgentEvent, JSONValue?) -> Void)?
    var onReady: (() -> Void)?                 // after successful Hello on every connection
    var onStateChange: ((State) -> Void)?      // main-thread

    private static let protocolVersion = "1.0"
    private static let callTimeout: TimeInterval = 15
    /// Maximum UTF-8 bytes in one NDJSON payload, including unterminated data.
    private static let maxNDJSONLineBytes = 64 * 1024

    private let queue = DispatchQueue(label: "hub.agent-client")
    private var conn: NWConnection?
    private var rx = Data()
    private var nextId: UInt64 = 1             // id 0 is reserved for the Hello handshake
    private var pending: [UInt64: (Result<JSONValue, AgentError>) -> Void] = [:]
    private var handshaked = false
    private var handshakeInFlight = false
    private var receiving = false
    private var timeoutTokens: [UInt64: DispatchWorkItem] = [:] // queue-confined
    private var retry = 0
    private var stopped = false
    private var reconnectScheduled = false

    static var defaultSocketPath: String {
        let dir = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask)
            .first ?? URL(fileURLWithPath: NSHomeDirectory())
                .appendingPathComponent("Library/Application Support")
        return dir.appendingPathComponent("override-hub/agent.sock").path
    }

    init(socketPath: String = AgentClient.defaultSocketPath) {
        self.socketPath = socketPath
    }

    func start() { queue.async { [weak self] in self?.connect() } }

    func stop() {
        queue.async { [weak self] in
            guard let self else { return }
            self.stopped = true
            self.teardown(.dropped)
        }
    }

    /// Fire an RPC. Completion runs on main; fails fast when offline so the
    /// UI can surface "agent not reachable" instead of hanging.
    func call(_ method: AgentMethod, _ completion: @escaping (Result<JSONValue, AgentError>) -> Void) {
        queue.async { [weak self] in
            guard let self, self.handshaked, let conn = self.conn else {
                DispatchQueue.main.async { completion(.failure(.notConnected)) }
                return
            }
            let id = self.nextId
            self.nextId += 1
            self.pending[id] = { res in DispatchQueue.main.async { completion(res) } }
            let frame: JSONValue = .object(["id": .unsigned(id), "method": method.requestJSON])
            guard self.send(frame, on: conn, failure: { [weak self] in self?.finish(id: id, result: .failure(.sendFailed)); self?.handleFailure() }) else {
                self.finish(id: id, result: .failure(.encodingFailed))
                return
            }
            let work = DispatchWorkItem {
                self.finish(id: id, result: .failure(.timeout))
            }
            self.timeoutTokens[id] = work
            self.queue.asyncAfter(deadline: .now() + Self.callTimeout, execute: work)
        }
    }

    @discardableResult
    private func send(_ value: JSONValue, on conn: NWConnection, failure: @escaping () -> Void = {}) -> Bool {
        guard let data = try? JSONEncoder().encode(value) else { return false }
        var line = data
        line.append(UInt8(ascii: "\n"))
        conn.send(content: line, completion: .contentProcessed { [weak self] error in
            guard let self, error != nil else { return }
            self.queue.async { [weak self] in
                guard let self, self.conn === conn else { return }
                failure()
            }
        })
        return true
    }

    // MARK: Connection lifecycle

    private func connect() {
        guard !stopped else { return }
        DispatchQueue.main.async { [weak self] in self?.onStateChange?(.connecting) }
        guard FileManager.default.fileExists(atPath: socketPath) else {
            // No socket yet (agent not launched): back off without a doomed syscall.
            scheduleReconnect()
            return
        }
        let c = NWConnection(to: .unix(path: socketPath), using: .tcp)
        conn = c
        c.stateUpdateHandler = { [weak self] state in
            self?.queue.async { self?.handleState(state, conn: c) }
        }
        c.start(queue: queue)
    }

    private func handleState(_ state: NWConnection.State, conn c: NWConnection) {
        guard c === conn else { return } // stale handler from a replaced connection
        switch state {
        case .ready:
            rx = Data()
            retry = 0
            receiving = false
            guard !handshaked, !handshakeInFlight else { return }
            handshake(on: c)
            receiveNext(on: c)
        case .failed:
            handleFailure()
        case .cancelled:
            teardown(.dropped)
            scheduleReconnect()
        default:
            break // setup / waiting: NWConnection keeps trying; we back off only on .failed
        }
    }

    private func handshake(on c: NWConnection) {
        handshakeInFlight = true
        let hello = AgentMethod.hello(version: Self.protocolVersion)
        pending[0] = { [weak self] res in
            guard let self else { return }
            self.handshakeInFlight = false
            switch res {
            case .success(let v):
                if let hr = JSONValue.decode(v, as: HelloResult.self), hr.version.hasPrefix("1") {
                    self.handshaked = true
                    DispatchQueue.main.async {
                        self.onStateChange?(.ready)
                        self.onReady?()
                    }
                } else {
                    NSLog("[gui] agent speaks protocol \(JSONValue.decode(v, as: HelloResult.self)?.version ?? "?"); this client speaks 1.x — update the GUI")
                    self.handleFailure()
                }
            case .failure:
                self.handleFailure()
            }
        }
        guard send(.object(["id": .unsigned(0), "method": hello.requestJSON]), on: c, failure: { [weak self] in self?.handleFailure() }) else { handleFailure(); return }
        let work = DispatchWorkItem { [weak self] in
            self?.finish(id: 0, result: .failure(.timeout))
        }
        timeoutTokens[0] = work
        queue.asyncAfter(deadline: .now() + Self.callTimeout, execute: work)
    }

    private func handleFailure() {
        guard conn != nil else { return }
        teardown(.dropped)
        scheduleReconnect()
    }

    private func teardown(_ reason: AgentError) {
        handshaked = false
        handshakeInFlight = false
        receiving = false
        let c = conn
        conn = nil
        c?.stateUpdateHandler = nil
        c?.cancel()
        let callbacks = Array(pending.values)
        pending.removeAll()
        timeoutTokens.values.forEach { $0.cancel() }
        timeoutTokens.removeAll()
        for cb in callbacks { cb(.failure(reason)) }
        DispatchQueue.main.async { [weak self] in self?.onStateChange?(.offline) }
    }

    private func scheduleReconnect() {
        guard !stopped, !reconnectScheduled else { return }
        reconnectScheduled = true
        let delay = min(30.0, pow(2.0, Double(min(retry, 5))))
        retry += 1
        queue.asyncAfter(deadline: .now() + delay) { [weak self] in self?.reconnectScheduled = false; self?.connect() }
    }

    // MARK: Receiving + newline framing

    private func receiveNext(on c: NWConnection) {
        guard !receiving else { return }
        receiving = true
        c.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] data, _, isComplete, error in
            guard let self else { return }
            self.queue.async {
                guard c === self.conn else { return }
                self.receiving = false
                if let data {
                    self.rx.append(data)
                    self.drainLines()
                }
                if error != nil || isComplete {
                    self.handleFailure() // error or EOF: agent gone → reconnect
                    return
                }
                self.receiveNext(on: c)
            }
        }
    }

    private func drainLines() {
        while let nl = rx.firstIndex(of: UInt8(ascii: "\n")) {
            guard nl - rx.startIndex <= Self.maxNDJSONLineBytes else { handleFailure(); return }
            // \r is stripped defensively by whitespace trimming below.
            let slice = rx.subdata(in: rx.startIndex..<nl)
            rx.removeSubrange(rx.startIndex...nl)
            guard let text = String(data: slice, encoding: .utf8), !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                continue // blank / keep-alive line
            }
            handleLine(text)
        }
        if rx.count > Self.maxNDJSONLineBytes { handleFailure() }
    }

    private func handleLine(_ line: String) {
        guard let data = line.data(using: .utf8),
              let obj = try? JSONDecoder().decode([String: JSONValue].self, from: data) else {
            NSLog("[gui] agent sent a non-JSON line: \(line.prefix(120))")
            return
        }
        // Untagged demux in the documented order: method → event → id.
        if obj["method"] != nil {
            return // the agent does not issue requests today; ignore
        }
        if let name = obj["event"]?.stringValue, let event = AgentEvent(rawValue: name) {
            DispatchQueue.main.async { [weak self] in self?.onEvent?(event, obj["payload"]) }
            return
        }
        if let id = obj["id"]?.uintValue {
            if let errObj = obj["error"], let err = JSONValue.decode(errObj, as: RpcError.self) {
                finish(id: id, result: .failure(.server(err)))
            } else {
                finish(id: id, result: .success(obj["result"] ?? .null))
            }
        }
    }

    private func finish(id: UInt64, result: Result<JSONValue, AgentError>) {
        guard let callback = pending.removeValue(forKey: id) else { return }
        timeoutTokens.removeValue(forKey: id)?.cancel()
        callback(result)
    }
}
