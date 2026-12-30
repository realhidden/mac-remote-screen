import NetBoot
import StickWriter
import SwiftUI

/// Settings > Other Macs: what the other Macs get, and the two ways to start them: from a USB stick
/// that is written here, or over a network cable.
struct OtherMacsTab: View {
    @ObservedObject private var setup = SetupModel.shared
    @ObservedObject private var stick = StickModel.shared
    @ObservedObject private var net = NetBootModel.shared
    @State private var confirming = false

    var body: some View {
        Form {
            Section {
                Text("Another Mac becomes a screen for this one when it starts from a USB stick or over the network. Nothing on its disk changes. Both ways use these settings.")
                    .foregroundStyle(.secondary)
            }
            SetupFields(setup: setup)
            usb
            network
            if net.on, NetBootModel.files?.hasOpenFirmware == true { openFirmware }
            if net.on { log }
        }
        .formStyle(.grouped)
        .confirmationDialog("Erase “\(stick.stick?.title ?? "")”?", isPresented: $confirming) {
            Button("Erase and Write", role: .destructive) { stick.write(system: true) }
        } message: {
            Text("Everything on it will be lost. macOS may ask for an administrator's password.")
        }
        .task { await stick.watch() }
    }

    private var usb: some View {
        Section("Start from a USB stick") {
            Text("For Intel Macs, and PowerPC G3 and G4. Hold Option (⌥) when you switch one on, and choose the stick.")
                .font(.callout).foregroundStyle(.secondary)
            Picker("USB stick", selection: $stick.selected) {
                Text(stick.sticks.isEmpty ? "Plug one in" : "Choose…").tag(String?.none)
                ForEach(stick.sticks) { Text($0.title).tag(String?.some($0.id)) }
            }
            switch stick.state {
            case .idle:
                EmptyView()
            case .working(let what, let part):
                ProgressView(value: part) { Text(what) }
            case .done(let what):
                Label(what, systemImage: "checkmark.circle.fill").foregroundStyle(.green)
            case .failed(let why):
                Label(why, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
            }
            if StickModel.image == nil {
                Text("This build of the app has no stick image in it.").font(.callout).foregroundStyle(.secondary)
            } else if let p = stick.problem, stick.stick != nil, !stick.busy {
                Text(p).font(.callout).foregroundStyle(.secondary)
            }
            HStack {
                Spacer()
                if stick.busy {
                    Button("Cancel", role: .cancel) { stick.cancel() }
                } else {
                    if stick.stick?.isOurs == true {
                        Button("Change Settings Only") { stick.write(system: false) }.disabled(stick.problem != nil)
                    }
                    Button("Write Stick…") { confirming = true }
                        .disabled(stick.problem != nil || StickModel.image == nil)
                }
            }
        }
    }

    private var network: some View {
        Section("Start over the network") {
            Toggle("Let other Macs start from this one", isOn: $net.on)
                .disabled(NetBootModel.files == nil)
            Text("For Intel Macs with a network cable, on the same network as this Mac. Hold Option (⌥) when you switch one on and choose “\(NetBootModel.name)”, or hold N. The settings travel without encryption.")
                .font(.callout).foregroundStyle(.secondary)
            if NetBootModel.files == nil {
                Text("This build of the app has no system for it.").font(.callout).foregroundStyle(.secondary)
            } else if net.on, let p = setup.problem {
                Label(p, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
            }
            if let p = net.problem {
                Label(p, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
            }
        }
    }

    private var openFirmware: some View {
        Section("iMac G3") {
            Text("An iMac G3 does not start from USB, so this Mac starts it over the network cable, and it goes on from the stick written above. Plug in the stick, hold ⌘⌥O F while you switch the iMac on, and type the first line. The iMac says when it wants the second, and what is missing if something is. Open Firmware uses the US keyboard layout.")
                .font(.callout).foregroundStyle(.secondary)
            TextField("Address for the iMac", text: $net.clientAddress, prompt: Text("a free one on this network"))
                .task { await net.suggestAddress() }
            if let line = OpenFirmware.command(client: net.clientAddress) {
                Text("\(line)\n\(OpenFirmware.word)")
                    .font(.body.monospaced())
                    .textSelection(.enabled)
            } else if !net.clientAddress.isEmpty {
                Text("Enter a free address on the same network as this Mac.").font(.callout).foregroundStyle(.secondary)
            }
        }
    }

    private var log: some View {
        Section {
            ForEach(net.log.reversed()) { l in
                HStack(alignment: .firstTextBaseline, spacing: 10) {
                    Text(l.at, format: .dateTime.hour().minute().second()).foregroundStyle(.secondary)
                    Text(l.who).foregroundStyle(.secondary).frame(width: 110, alignment: .leading)
                    Text(l.text)
                    Spacer(minLength: 0)
                }
                .font(.callout.monospacedDigit())
                .textSelection(.enabled)
            }
        } header: {
            HStack {
                Text("Network log")
                Spacer()
                Button("Copy") { net.copyLog() }.controlSize(.small)
            }
        }
    }
}
