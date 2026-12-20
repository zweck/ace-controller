import SwiftUI

struct SetupView: View {
    let onConnect: (AceTarget) -> Void

    @State private var hosts = KeychainStore.shared.savedHosts()
    @State private var editing: SavedHost?
    @State private var name = ""
    @State private var confirmRemoval = false
    @State private var rawLink: String = ""
    @State private var errorMessage: String?
    @State private var showingScanner = false

    var body: some View {
        ZStack {
            Color(uiColor: .systemBackground).ignoresSafeArea()

            ScrollView {
                VStack(spacing: 22) {
                    Spacer(minLength: 24)

                    VStack(spacing: 8) {
                        Text("ACE")
                            .font(.system(size: 28, weight: .bold, design: .rounded))
                            .tracking(8)
                            .foregroundStyle(.primary)
                        Text("Direct encrypted link to your paired computer")
                            .font(.subheadline)
                            .foregroundStyle(Color.primary.opacity(0.68))
                            .multilineTextAlignment(.center)
                    }

                    VStack(alignment: .leading, spacing: 14) {
                        Text("PAIRING LINK OR HOST URL")
                            .font(.caption.weight(.semibold))
                            .tracking(1.2)
                            .foregroundStyle(.secondary)

                        TextField("ace://direct?endpoint=… or http://100.x.y.z:7070", text: $rawLink)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled(true)
                            .keyboardType(.URL)
                            .padding(12)
                            .background(Color.primary.opacity(0.06))
                            .overlay(
                                RoundedRectangle(cornerRadius: 12)
                                    .stroke(Color.primary.opacity(0.14), lineWidth: 1)
                            )
                            .clipShape(RoundedRectangle(cornerRadius: 12))
                            .foregroundStyle(.primary)

                        if let errorMessage {
                            Text(errorMessage)
                                .font(.caption)
                                .foregroundStyle(Color.red)
                        }

                        HStack(spacing: 10) {
                            Button {
                                connectInput(rawLink)
                            } label: {
                                Text("Connect")
                                    .font(.subheadline.weight(.semibold))
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 12)
                            }
                            .buttonStyle(.borderedProminent)
                            .tint(Color(red: 108 / 255.0, green: 238 / 255.0, blue: 240 / 255.0))
                            .foregroundStyle(Color(red: 11 / 255.0, green: 12 / 255.0, blue: 18 / 255.0))

                            Button {
                                showingScanner = true
                            } label: {
                                Label("Scan QR", systemImage: "qrcode.viewfinder")
                                    .font(.subheadline.weight(.semibold))
                                    .padding(.vertical, 12)
                                    .padding(.horizontal, 14)
                            }
                            .buttonStyle(.bordered)
                            .tint(.primary)
                        }

                        if !hosts.isEmpty {
                            Divider().background(Color.primary.opacity(0.12))
                            Text("Saved hosts").font(.headline)
                            ForEach(hosts) { host in
                                if let target = AceTarget.parse(host.url) {
                                    HStack {
                                        Button {
                                            onConnect(target)
                                        } label: {
                                            HStack {
                                                Image(systemName: "server.rack")
                                                VStack(alignment: .leading, spacing: 3) {
                                                    Text(host.name.isEmpty ? target.address : host.name)
                                                        .font(.subheadline.weight(.semibold))
                                                    if !host.name.isEmpty {
                                                        Text(target.address).font(.caption).foregroundStyle(.secondary)
                                                    }
                                                }
                                                .lineLimit(2)
                                                .truncationMode(.middle)
                                                Spacer()
                                            }
                                            .frame(minHeight: 44)
                                        }
                                        .foregroundStyle(.primary)
                                        Menu {
                                            Button("Rename") {
                                                name = host.name
                                                editing = host
                                            }
                                            Button("Remove shortcut", role: .destructive) {
                                                editing = host
                                                confirmRemoval = true
                                            }
                                        } label: {
                                            Image(systemName: "ellipsis").frame(width: 44, height: 44)
                                        }
                                    }
                                }
                            }
                        }
                    }
                    .padding(20)
                    .background(Color.primary.opacity(0.05))
                    .overlay(
                        RoundedRectangle(cornerRadius: 18)
                            .stroke(Color.primary.opacity(0.12), lineWidth: 1)
                    )
                    .clipShape(RoundedRectangle(cornerRadius: 18))

                    Text("On your computer, open ACE and choose Set up phone to display a pairing QR code.")
                        .font(.caption)
                        .foregroundStyle(Color.primary.opacity(0.55))
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 12)

                    Spacer()
                }
                .padding(.horizontal, 20)
            }
        }
        .alert("Rename host", isPresented: Binding(
            get: { editing != nil && !confirmRemoval },
            set: { if !$0 { editing = nil } }
        ), presenting: editing) { host in
            TextField("Host name", text: $name)
            Button("Save") { update(host, name: name) }
            Button("Cancel", role: .cancel) {}
        }
        .alert("Remove this shortcut?", isPresented: $confirmRemoval, presenting: editing) { host in
            Button("Remove", role: .destructive) { update(host, name: nil) }
            Button("Cancel", role: .cancel) { editing = nil }
        } message: { _ in
            Text("Pairing and data on the computer will stay intact.")
        }
        .sheet(isPresented: $showingScanner) {
            NavigationStack {
                QRScannerView { scanned in
                    showingScanner = false
                    rawLink = scanned
                    connectInput(scanned)
                }
                .ignoresSafeArea()
                .navigationTitle("Scan ACE Pairing QR")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Cancel") { showingScanner = false }
                    }
                }
            }
        }
    }

    private func update(_ host: SavedHost, name: String?) {
        KeychainStore.shared.editHost(host.id, name: name)
        editing = nil
        hosts = KeychainStore.shared.savedHosts()
    }

    private func connectInput(_ value: String) {
        if let parsed = AceTarget.parse(value) {
            errorMessage = nil
            onConnect(parsed)
        } else {
            errorMessage = "Enter a valid ace://direct?… link or http(s):// host URL."
        }
    }
}
