import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

struct GateSession: Codable, Equatable, Sendable {
    let sessionToken: String
    let userId: String
    let role: String
    let expiresAt: String

    var expiry: Date? {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions.insert(.withFractionalSeconds)
        return formatter.date(from: expiresAt) ?? ISO8601DateFormatter().date(from: expiresAt)
    }
}

struct GateEvent: Decodable, Equatable, Identifiable, Sendable {
    let id: String
    let sender: String
    let state: String
    let serverReceivedAt: String
}

enum GateError: LocalizedError, Equatable {
    case invalidOrigin, invalidEvent, invalidResponse, unauthorized, forbidden, unavailable

    var errorDescription: String? {
        switch self {
        case .invalidOrigin: return "Enter an HTTPS server URL without credentials, a path, or a query."
        case .invalidEvent: return "This event ID cannot be used."
        case .invalidResponse: return "The server returned an unexpected response."
        case .unauthorized: return "Sign-in failed or expired."
        case .forbidden: return "Your account cannot perform this action."
        case .unavailable: return "The server could not complete this action."
        }
    }
}

struct GateOrigin: Equatable, Codable, Sendable {
    let url: URL

    init(_ input: String) throws {
        guard var parts = URLComponents(string: input.trimmingCharacters(in: .whitespacesAndNewlines)),
              parts.scheme?.lowercased() == "https",
              let host = parts.host, !host.isEmpty,
              parts.user == nil, parts.password == nil, parts.query == nil, parts.fragment == nil,
              parts.path.isEmpty || parts.path == "/",
              parts.port.map({ 1...65535 ~= $0 }) ?? true else { throw GateError.invalidOrigin }
        parts.scheme = "https"
        parts.host = host.lowercased()
        parts.path = ""
        if parts.port == 443 { parts.port = nil }
        guard let url = parts.url else { throw GateError.invalidOrigin }
        self.url = url
    }
}

private final class NoRedirect: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest,
                    completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

struct DashboardAPI: Sendable {
    let origin: GateOrigin
    private let network: URLSession

    init(origin: GateOrigin, network: URLSession? = nil) {
        self.origin = origin
        if let network { self.network = network; return }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieStorage = nil
        configuration.urlCredentialStorage = nil
        configuration.urlCache = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.timeoutIntervalForRequest = 15
        configuration.timeoutIntervalForResource = 30
        self.network = URLSession(configuration: configuration, delegate: NoRedirect(), delegateQueue: nil)
    }

    private struct Login: Encodable {
        let mode = "simple_signin"
        let username: String
        let password: String
        let totpCode: String?
    }
    private struct Logout: Encodable { let sessionToken: String }
    private struct Feed: Decodable { let events: [GateEvent] }
    private struct Claim: Decodable { let id: String; let state: String }

    func signIn(username: String, password: String, totp: String?) async throws -> GateSession {
        let body = try encode(Login(username: username, password: password, totpCode: totp))
        let session = try decode(GateSession.self, from: await request("auth/login", method: "POST", body: body))
        guard !session.sessionToken.isEmpty, let expiry = session.expiry, expiry > Date() else {
            throw GateError.invalidResponse
        }
        return session
    }

    func list(token: String) async throws -> [GateEvent] {
        let bytes = try await request("events", token: token, query: [URLQueryItem(name: "limit", value: "30")])
        return try decode(Feed.self, from: bytes).events
    }

    func claim(_ id: String, token: String) async throws {
        let allowed = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-")
        guard !id.isEmpty, id.utf8.count <= 128, id.unicodeScalars.allSatisfy(allowed.contains) else {
            throw GateError.invalidEvent
        }
        let bytes = try await request("events/\(id)/claim", method: "POST", token: token)
        let result = try decode(Claim.self, from: bytes)
        guard result.id == id, result.state == "claimed" else { throw GateError.invalidResponse }
    }

    func logout(token: String) async throws {
        _ = try await request("auth/logout", method: "POST", token: token, body: encode(Logout(sessionToken: token)))
    }

    private func request(_ suffix: String, method: String = "GET", token: String? = nil,
                         body: Data? = nil, query: [URLQueryItem] = []) async throws -> Data {
        guard var parts = URLComponents(url: origin.url, resolvingAgainstBaseURL: false) else {
            throw GateError.invalidOrigin
        }
        parts.path = "/api/v1/" + suffix
        if !query.isEmpty { parts.queryItems = query }
        guard let url = parts.url else { throw GateError.invalidOrigin }
        var req = URLRequest(url: url)
        req.httpMethod = method
        req.setValue("application/json", forHTTPHeaderField: "Accept")
        if let token { req.setValue("Bearer " + token, forHTTPHeaderField: "Authorization") }
        if let body {
            req.httpBody = body
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (bytes, response) = try await network.data(for: req)
        guard let http = response as? HTTPURLResponse,
              http.url?.scheme == "https", http.url?.host == origin.url.host, http.url?.port == origin.url.port else {
            throw GateError.invalidResponse
        }
        switch http.statusCode {
        case 200...299: return bytes
        case 401: throw GateError.unauthorized
        case 403: throw GateError.forbidden
        default: throw GateError.unavailable
        }
    }

    private func decode<T: Decodable>(_ type: T.Type, from bytes: Data) throws -> T {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        do { return try decoder.decode(type, from: bytes) } catch { throw GateError.invalidResponse }
    }

    private func encode<T: Encodable>(_ value: T) throws -> Data {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        return try encoder.encode(value)
    }
}
