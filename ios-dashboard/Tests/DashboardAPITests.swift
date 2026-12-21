import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import XCTest
@testable import GateModel

final class DashboardAPITests: XCTestCase {
    final class Fixture: URLProtocol, @unchecked Sendable {
        static var handler: ((URLRequest) throws -> (Int, String))?
        override class func canInit(with request: URLRequest) -> Bool { true }
        override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
        override func startLoading() {
            do {
                guard let handler = Self.handler, let url = request.url else { throw GateError.invalidResponse }
                let (code, json) = try handler(request)
                guard let reply = HTTPURLResponse(url: url, statusCode: code, httpVersion: nil,
                                                  headerFields: ["Content-Type": "application/json"]) else {
                    throw GateError.invalidResponse
                }
                client?.urlProtocol(self, didReceive: reply, cacheStoragePolicy: .notAllowed)
                client?.urlProtocol(self, didLoad: Data(json.utf8))
                client?.urlProtocolDidFinishLoading(self)
            } catch {
                client?.urlProtocol(self, didFailWithError: error)
            }
        }
        override func stopLoading() {}
    }

    private func api() throws -> DashboardAPI {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [Fixture.self]
        return DashboardAPI(origin: try GateOrigin("https://gateway.example"), network: URLSession(configuration: config))
    }

    func testOriginRejectsCleartextAndEmbeddedCredentials() throws {
        for input in ["http://gateway.example", "https://a:b@gateway.example", "https://gateway.example/admin",
                      "https://gateway.example/?token=secret", "https://gateway.example/#relay", "gateway.example"] {
            XCTAssertThrowsError(try GateOrigin(input), input)
        }
        XCTAssertEqual(try GateOrigin(" HTTPS://Gateway.EXAMPLE:443/ ").url.absoluteString, "https://gateway.example")
    }

    func testAuthenticatedListAndClaimNeverPlaceTokenInURL() async throws {
        Fixture.handler = { request in
            XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer synthetic-session")
            XCTAssertFalse(request.url!.absoluteString.contains("synthetic-session"))
            switch (request.httpMethod, request.url!.path) {
            case ("GET", "/api/v1/event-summaries"):
                XCTAssertEqual(request.url?.query, "limit=30")
                return (200, #"{"events":[{"id":"one","state":"new","server_received_at":"2026-01-01T10:00:00Z"}]}"#)
            case ("POST", "/api/v1/events/one/claim"):
                return (200, #"{"id":"one","state":"claimed"}"#)
            default:
                throw GateError.invalidResponse
            }
        }
        let client = try api()
        let feed = try await client.list(token: "synthetic-session")
        XCTAssertEqual(feed.map(\.id), ["one"])
        try await client.claim(feed[0].id, token: "synthetic-session")
        do {
            try await client.claim("../forbidden", token: "synthetic-session")
            XCTFail("Expected path rejection")
        } catch { XCTAssertEqual(error as? GateError, .invalidEvent) }
    }

    func testOlderServerDoesNotFallBackToFullEventFeed() async throws {
        Fixture.handler = { request in
            XCTAssertEqual(request.url?.path, "/api/v1/event-summaries")
            return (404, "{}")
        }
        do {
            _ = try await api().list(token: "synthetic-session")
            XCTFail("Expected failure for older server")
        } catch { XCTAssertEqual(error as? GateError, .unavailable) }
    }

    func testLoginBodyAndOptionalTOTP() async throws {
        Fixture.handler = { request in
            XCTAssertEqual(request.httpMethod, "POST")
            XCTAssertEqual(request.url?.path, "/api/v1/auth/login")
            XCTAssertNil(request.url?.query)
            XCTAssertNil(request.value(forHTTPHeaderField: "Authorization"))
            let bytes: Data
            if let body = request.httpBody {
                bytes = body
            } else {
                let stream = try XCTUnwrap(request.httpBodyStream)
                stream.open()
                defer { stream.close() }
                var buffer = [UInt8](repeating: 0, count: 1024)
                var output = Data()
                while true {
                    let count = stream.read(&buffer, maxLength: 1024)
                    if count == 0 { break }
                    guard count > 0 else { throw GateError.invalidResponse }
                    output.append(contentsOf: buffer.prefix(count))
                }
                bytes = output
            }
            let json = try XCTUnwrap(JSONSerialization.jsonObject(with: bytes) as? [String: String])
            XCTAssertEqual(json, ["mode":"simple_signin", "username":"fixture", "password":"fixture-password", "totp_code":"123456"])
            return (200, #"{"session_token":"fixture-token","user_id":"fixture","role":"operator","expires_at":"2099-01-01T10:00:00.123Z"}"#)
        }
        let session = try await api().signIn(username: "fixture", password: "fixture-password", totp: "123456")
        XCTAssertEqual(session.sessionToken, "fixture-token")
        XCTAssertNotNil(session.expiry)
    }

    func testHTTP401And403AreDistinctAndBodiesAreNotSurfaced() async throws {
        let client = try api()
        let statuses: [(Int, GateError)] = [(401, .unauthorized), (403, .forbidden)]
        for (code, expected) in statuses {
            Fixture.handler = { _ in (code, #"{"error":"private test detail"}"#) }
            do {
                _ = try await client.list(token: "fixture-token")
                XCTFail("Expected rejection")
            } catch {
                XCTAssertEqual(error as? GateError, expected)
                XCTAssertFalse(error.localizedDescription.contains("private test detail"))
            }
        }
    }
}
