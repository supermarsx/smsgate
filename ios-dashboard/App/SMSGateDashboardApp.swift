import Foundation
import Security
import SwiftUI

struct SavedLogin: Codable {
    let origin: String
    let session: GateSession
}

struct LoginVault {
    private static let service = "com.supermarsx.smsgate.dashboard"
    private static let account = "operator-session"

    private var item: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: Self.service,
         kSecAttrAccount as String: Self.account]
    }

    func read() -> SavedLogin? {
        var query = item
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data else { return nil }
        return try? JSONDecoder().decode(SavedLogin.self, from: data)
    }

    func save(_ login: SavedLogin) throws {
        let data = try JSONEncoder().encode(login)
        let updated = SecItemUpdate(item as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if updated == errSecSuccess { return }
        guard updated == errSecItemNotFound else { throw VaultError() }
        var query = item
        query[kSecValueData as String] = data
        query[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        guard SecItemAdd(query as CFDictionary, nil) == errSecSuccess else { throw VaultError() }
    }

    func clear() throws {
        let status = SecItemDelete(item as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw VaultError() }
    }

    struct VaultError: LocalizedError {
        var errorDescription: String? { "The session could not be updated in Keychain." }
    }
}

@MainActor
final class OperatorModel: ObservableObject {
    @Published var originText = ""
    @Published var username = ""
    @Published var password = ""
    @Published var totp = ""
    @Published private(set) var session: GateSession?
    @Published private(set) var events: [GateEvent] = []
    @Published private(set) var isBusy = false
    @Published private(set) var error: String?
    private var api: DashboardAPI?
    private var expirationTask: Task<Void, Never>?
    private let vault = LoginVault()

    func restore() async {
        guard session == nil, !isBusy, let login = vault.read() else { return }
        guard let origin = try? GateOrigin(login.origin),
              let expiry = login.session.expiry, expiry > Date() else {
            do { try vault.clear() } catch { self.error = error.localizedDescription }
            return
        }
        originText = origin.url.absoluteString
        api = DashboardAPI(origin: origin)
        session = login.session
        monitorExpiry(expiry)
        await refresh()
    }

    func signIn() async {
        guard !isBusy else { return }
        isBusy = true; defer { isBusy = false }
        error = nil
        let secret = password
        password = ""
        let code = totp
        totp = ""
        do {
            let origin = try GateOrigin(originText)
            let client = DashboardAPI(origin: origin)
            let login = try await client.signIn(username: username, password: secret, totp: code.isEmpty ? nil : code)
            guard let expiry = login.expiry else { throw GateError.invalidResponse }
            // Never retain an active server session if local credential storage fails.
            do { try vault.save(SavedLogin(origin: origin.url.absoluteString, session: login)) }
            catch {
                try? await client.logout(token: login.sessionToken)
                throw error
            }
            originText = origin.url.absoluteString
            api = client
            session = login
            monitorExpiry(expiry)
            events = try await client.list(token: login.sessionToken)
        } catch { handle(error) }
    }

    func refresh() async {
        guard !isBusy, let api, let token = session?.sessionToken else { return }
        isBusy = true; defer { isBusy = false }
        error = nil
        do {
            let latest = try await api.list(token: token)
            if session?.sessionToken == token { events = latest }
        } catch { handle(error) }
    }

    func claim(_ event: GateEvent) async {
        guard !isBusy, event.state == "new", let api, let token = session?.sessionToken else { return }
        isBusy = true; defer { isBusy = false }
        error = nil
        do {
            try await api.claim(event.id, token: token)
            let latest = try await api.list(token: token)
            if session?.sessionToken == token { events = latest }
        } catch { handle(error) }
    }

    func logout() async {
        guard !isBusy else { return }
        isBusy = true; defer { isBusy = false }
        let client = api
        let token = session?.sessionToken
        clearSession()
        if let client, let token {
            do { try await client.logout(token: token) }
            catch { self.error = "Signed out on this device. The server could not confirm session revocation." }
        }
    }

    private func monitorExpiry(_ expiry: Date) {
        expirationTask?.cancel()
        expirationTask = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(max(0, expiry.timeIntervalSinceNow))) }
            catch { return }
            self?.clearSession()
        }
    }

    private func clearSession() {
        expirationTask?.cancel()
        expirationTask = nil
        session = nil
        api = nil
        events = []
        error = nil
        do { try vault.clear() } catch { self.error = error.localizedDescription }
    }

    private func handle(_ failure: Error) {
        if let gate = failure as? GateError {
            if gate == .unauthorized, session != nil { clearSession() }
            error = gate.localizedDescription
        } else if let vault = failure as? LoginVault.VaultError {
            error = vault.localizedDescription
        } else {
            error = "Could not reach the server securely. Check its address and certificate."
        }
    }
}

@main
struct SMSGateDashboardApp: App {
    @StateObject private var model = OperatorModel()
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            NavigationStack {
                if let session = model.session {
                    List {
                        Section("Signed in as \(session.userId)") {
                            if let error = model.error { Text(error).foregroundStyle(.red) }
                            if model.events.isEmpty { Text("No events available.").foregroundStyle(.secondary) }
                            ForEach(model.events) { event in
                                VStack(alignment: .leading, spacing: 6) {
                                    Text(event.sender).font(.headline)
                                    Text(event.serverReceivedAt).font(.footnote).foregroundStyle(.secondary)
                                    Text(event.state.capitalized).font(.subheadline)
                                    if event.state == "new" {
                                        Button("Claim event") { Task { await model.claim(event) } }
                                            .disabled(model.isBusy)
                                    }
                                }
                            }
                        }
                    }
                    .refreshable { await model.refresh() }
                    .toolbar {
                        ToolbarItem(placement: .primaryAction) {
                            Button("Sign out") { Task { await model.logout() } }.disabled(model.isBusy)
                        }
                    }
                    .navigationTitle("SMSGate")
                    .privacySensitive()
                } else {
                    Form {
                        Section("Operator sign-in") {
                            TextField("HTTPS server URL", text: $model.originText)
                                .keyboardType(.URL).textContentType(.URL)
                                .textInputAutocapitalization(.never).autocorrectionDisabled()
                                .accessibilityIdentifier("server-origin")
                            TextField("Username", text: $model.username)
                                .textContentType(.username).textInputAutocapitalization(.never)
                            SecureField("Password", text: $model.password).textContentType(.password)
                            SecureField("Authenticator code (optional)", text: $model.totp)
                                .textContentType(.oneTimeCode).keyboardType(.numberPad)
                            Button("Sign in") { Task { await model.signIn() } }
                                .disabled(model.isBusy || model.originText.isEmpty || model.username.isEmpty || model.password.isEmpty)
                        }
                        Section {
                            Text("Dashboard preview. Connect only to a trusted HTTPS SMSGate server with bearer-only authorization and event permissions. This app does not read or relay SMS from your iPhone.")
                                .foregroundStyle(.secondary)
                            if let error = model.error { Text(error).foregroundStyle(.red) }
                        }
                    }
                    .navigationTitle("SMSGate")
                }
            }
            .overlay {
                if phase != .active { Color(uiColor: .systemBackground).ignoresSafeArea().accessibilityHidden(true) }
            }
            .task { await model.restore() }
        }
    }
}
