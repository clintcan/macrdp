import SwiftUI

/// Keep the wire rectangle as the key, so changing a percentage never
/// depends on the order in which the client reported the displays.
struct MonitorScale: Equatable {
    static let example = "1920x1080:0:0@125,2560x1440:1920:0@150"
    let rectangle: String
    var percent: Int

    static func parse(_ profile: String) -> [Self]? {
        if profile.isEmpty || profile == "auto" { return [] }
        var rows: [Self] = []
        for item in profile.components(separatedBy: ",") {
            let fields = item.components(separatedBy: "@")
            guard fields.count == 2, let value = UInt32(fields[1]), (100...200).contains(value) else { return nil }
            let parts = fields[0].components(separatedBy: ":")
            let size = parts[0].components(separatedBy: "x")
            guard size.count == 2, parts.count == 3,
                  let w = UInt16(size[0]), let h = UInt16(size[1]),
                  (200...8192).contains(w), (200...8192).contains(h),
                  let x = Int16(parts[1]), let y = Int16(parts[2]),
                  fields[0] == "\(w)x\(h):\(x):\(y)",
                  !rows.contains(where: { $0.rectangle == fields[0] }) else { return nil }
            rows.append(Self(rectangle: fields[0], percent: Int(value)))
        }
        guard (2...16).contains(rows.count), rows.filter({ $0.rectangle.hasSuffix(":0:0") }).count == 1 else { return nil }
        return rows
    }

    static func encode(_ rows: [Self]) -> String {
        rows.map { "\($0.rectangle)@\($0.percent)" }.joined(separator: ",")
    }
}

struct MonitorScaling: View {
    @ObservedObject var model: SettingsModel
    private let key = "MONITOR_SCALE_PROFILE"

    var body: some View {
        Toggle(isOn: model.boolBinding("ENABLE_MONITOR_SCALE")) {
            Text(L("Scale each remote monitor"))
            Text(L("Follow client scale updates. Use the saved percentages only for a matching layout when the client omits them."))
        }
        if model.bool("ENABLE_MONITOR_SCALE") {
            if let rows = MonitorScale.parse(model.string(key)) {
                ForEach(rows.indices, id: \.self) { index in
                    Stepper(value: Binding(
                        get: { rows[index].percent },
                        set: { value in
                            var updated = rows
                            updated[index].percent = value
                            model.setString(key, MonitorScale.encode(updated))
                        }), in: 100...200) {
                            Text(verbatim: "\(rows[index].rectangle)   \(rows[index].percent)%")
                                .monospacedDigit()
                        }
                }
            } else {
                Text(L("Invalid layout. Include the primary at 0:0 and at least one more monitor."))
                    .font(.caption).foregroundColor(.red)
            }
            TextField(L("Fallback layout"), text: model.stringBinding(key))
                .textFieldStyle(.roundedBorder)
            Text(L("Leave blank for automatic scaling or enter widthxheight:X:Y@percent (100–200) for each monitor."))
                .font(.caption).foregroundColor(.secondary)
            Text(verbatim: MonitorScale.example)
                .font(.caption.monospaced()).textSelection(.enabled)
        }
    }
}
