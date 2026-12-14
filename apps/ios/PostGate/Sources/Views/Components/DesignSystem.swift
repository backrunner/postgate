import PostGateShared
import SwiftUI

// MARK: - Color

extension Color {
    /// A color that adapts to the current appearance. Light values are dark enough
    /// to meet WCAG AA as text on white; dark values do the same on black.
    static func adaptive(_ light: UInt32, _ dark: UInt32) -> Color {
        Color(
            uiColor: UIColor { traits in
                let rgb = traits.userInterfaceStyle == .dark ? dark : light
                return UIColor(
                    red: CGFloat(rgb >> 16 & 255) / 255, green: CGFloat(rgb >> 8 & 255) / 255,
                    blue: CGFloat(rgb & 255) / 255, alpha: 1)
            })
    }
}

/// Status, method and syntax hues shared with PostGate Desktop (Tailwind 700 / 400).
/// Everything else is neutral, so color always carries a meaning.
enum Palette {
    static let emerald = Color.adaptive(0x047857, 0x34D399)
    static let blue = Color.adaptive(0x1D4ED8, 0x60A5FA)
    static let amber = Color.adaptive(0xB45309, 0xFBBF24)
    static let red = Color.adaptive(0xB91C1C, 0xF87171)
    static let orange = Color.adaptive(0xC2410C, 0xFB923C)
    static let purple = Color.adaptive(0x7E22CE, 0xC084FC)
    static let gray = Color.adaptive(0x52525B, 0xA1A1AA)
}

/// The zinc theme of PostGate Desktop (shadcn/ui): near-black on light backgrounds and near-white
/// on dark ones. The accent color asset holds the primary color, zinc-900 / zinc-50.
enum Zinc {
    /// Text and symbols on the primary color, as on a filled button. zinc-50 / zinc-900.
    static let onPrimary = Color.adaptive(0xFAFAFA, 0x18181B)
    /// The quiet fill of selected rows and icon tiles. zinc-100 / zinc-800.
    static let fill = Color.adaptive(0xF4F4F5, 0x27272A)
    /// Switches, which keep a white knob: the primary color in light appearance, zinc-400 in dark.
    static let control = Color.adaptive(0x18181B, 0xA1A1AA)
    /// Swipe actions, whose titles are always white. zinc-900 / zinc-600.
    static let action = Color.adaptive(0x18181B, 0x52525B)

    /// The window's tint: the accent color, except in a sidebar. A sidebar draws its selected row in
    /// the tint with a white title and tints the other rows' symbols, so in dark appearance it uses
    /// zinc-500, which suits both, instead of the near-white accent.
    static let windowTint = UIColor { traits in
        let high = traits.accessibilityContrast == .high
        let rgb: UInt32
        if traits.userInterfaceStyle == .dark {
            var sidebar = false
            if #available(iOS 18, *) {
                sidebar = traits.listEnvironment == .sidebar || traits.listEnvironment == .sidebarPlain
            }
            rgb = sidebar ? 0x71717A : high ? 0xFFFFFF : 0xFAFAFA
        } else {
            rgb = high ? 0x09090B : 0x18181B
        }
        return UIColor(
            red: CGFloat(rgb >> 16 & 255) / 255, green: CGFloat(rgb >> 8 & 255) / 255,
            blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }
}

enum HTTPColor {
    static func method(_ method: String) -> Color {
        switch method.uppercased() {
        case "GET": Palette.emerald
        case "POST": Palette.blue
        case "PUT", "PATCH": Palette.amber
        case "DELETE": Palette.red
        default: Palette.gray
        }
    }

    static func status(_ code: Int?) -> Color {
        switch (code ?? 0) / 100 {
        case 2: Palette.emerald
        case 3: Palette.blue
        case 4: Palette.amber
        case 5: Palette.red
        default: Palette.gray
        }
    }
}

// MARK: - Formatting

enum Format {
    static func duration(_ seconds: TimeInterval?) -> String? {
        guard let seconds, seconds.isFinite, seconds >= 0 else { return nil }
        let ms = seconds * 1000
        if ms < 1 { return "<1 ms" }
        if ms < 1000 { return "\(Int(ms.rounded())) ms" }
        return (seconds).formatted(.number.precision(.fractionLength(seconds < 10 ? 2 : 1))) + " s"
    }

    static func bytes(_ count: Int64) -> String {
        count == 0 ? "0 bytes" : count.formatted(.byteCount(style: .file))
    }

    static func bytes(_ count: Int) -> String { bytes(Int64(count)) }

    /// Reason phrases from RFC 9110 for common codes; other codes use the system text.
    static func reason(_ code: Int?) -> String {
        guard let code else { return "No Response" }
        switch code {
        case 100: return "Continue"
        case 101: return "Switching Protocols"
        case 200: return "OK"
        case 201: return "Created"
        case 202: return "Accepted"
        case 204: return "No Content"
        case 206: return "Partial Content"
        case 301: return "Moved Permanently"
        case 302: return "Found"
        case 303: return "See Other"
        case 304: return "Not Modified"
        case 307: return "Temporary Redirect"
        case 308: return "Permanent Redirect"
        case 400: return "Bad Request"
        case 401: return "Unauthorized"
        case 403: return "Forbidden"
        case 404: return "Not Found"
        case 405: return "Method Not Allowed"
        case 408: return "Request Timeout"
        case 409: return "Conflict"
        case 410: return "Gone"
        case 413: return "Content Too Large"
        case 415: return "Unsupported Media Type"
        case 422: return "Unprocessable Content"
        case 429: return "Too Many Requests"
        case 500: return "Internal Server Error"
        case 501: return "Not Implemented"
        case 502: return "Bad Gateway"
        case 503: return "Service Unavailable"
        case 504: return "Gateway Timeout"
        default: return HTTPURLResponse.localizedString(forStatusCode: code).capitalized
        }
    }

    static let commonStatusCodes = [200, 201, 204, 301, 302, 304, 400, 401, 403, 404, 409, 422, 429, 500, 502, 503]
}

/// Splits only the literal authority from the target, preserving the raw path and
/// query exactly as captured, including percent escapes.
struct URLParts {
    let host: String
    let path: String

    init(_ url: String) {
        guard let scheme = url.range(of: "://") else {
            host = ""
            path = url
            return
        }
        let rest = url[scheme.upperBound...]
        let cut = rest.firstIndex { "/?#".contains($0) } ?? rest.endIndex
        host = String(rest[..<cut])
        path = cut == rest.endIndex ? "/" : String(rest[cut...])
    }
}

// MARK: - Badges

/// A tinted, monospaced chip for an HTTP method. Fixed-width chips keep list
/// paths aligned; inline chips hug their text.
struct MethodBadge: View {
    let method: String
    var fixedWidth = false
    @ScaledMetric(relativeTo: .caption) private var width: CGFloat = 62

    var body: some View {
        // Selected rows use a quiet fill, so the method keeps its color there too.
        let color = HTTPColor.method(method)
        Text(method)
            .font(.caption.monospaced().weight(.bold))
            .lineLimit(1)
            .minimumScaleFactor(0.7)
            .foregroundStyle(color)
            .padding(.horizontal, 6)
            .padding(.vertical, 3)
            .frame(minWidth: fixedWidth ? width : nil)
            .background(color.opacity(0.13), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            .accessibilityLabel(method)
    }
}

/// The status code in its class color, optionally followed by the reason phrase.
struct StatusText: View {
    let code: Int?
    var showsReason = false
    var font: Font = .subheadline

    var body: some View {
        HStack(spacing: 5) {
            Text(code.map(String.init) ?? "—")
                .font(font.monospacedDigit().weight(.semibold))
                .foregroundStyle(HTTPColor.status(code))
            if showsReason, code != nil {
                Text(Format.reason(code)).font(font.weight(.medium)).foregroundStyle(.secondary)
            }
        }
        .lineLimit(1)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(code.map { "Status \($0), \(Format.reason($0))" } ?? "No response")
    }
}

/// A rounded icon tile in the theme's neutral fill. A dimmed tile marks something turned off.
struct IconTile: View {
    let symbol: String
    var dimmed = false
    @ScaledMetric(relativeTo: .body) private var size: CGFloat = 30

    var body: some View {
        Image(systemName: symbol)
            .font(.system(size: size * 0.5, weight: .semibold))
            // Explicit colors: inside a button, hierarchical styles take its tint.
            .foregroundStyle(dimmed ? Color(uiColor: .tertiaryLabel) : Color.primary)
            .frame(width: size, height: size)
            .background(Zinc.fill, in: RoundedRectangle(cornerRadius: size * 0.24, style: .continuous))
            .accessibilityHidden(true)
    }
}

/// A compact metric used in the detail header: a caption label above a value.
struct Metric: View {
    let title: LocalizedStringKey
    let value: String

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title).font(.caption).foregroundStyle(.secondary)
            Text(value).font(.subheadline.weight(.semibold).monospacedDigit()).lineLimit(1)
                .minimumScaleFactor(0.8)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}

// MARK: - Symbols

/// Toolbar glyphs. Liquid Glass supplies its own circular platter on iOS 26, so
/// circled variants would draw a ring inside a ring.
enum Symbol {
    static var more: String {
        if #available(iOS 26, *) { "ellipsis" } else { "ellipsis.circle" }
    }

    static func filter(active: Bool) -> String {
        if #available(iOS 26, *) {
            active ? "line.3.horizontal.decrease.circle.fill" : "line.3.horizontal.decrease"
        } else {
            active ? "line.3.horizontal.decrease.circle.fill" : "line.3.horizontal.decrease.circle"
        }
    }
}

// MARK: - Toast

struct ToastView: View {
    let toast: AppState.Toast

    var body: some View {
        Label(toast.message, systemImage: toast.symbol)
            .font(.subheadline.weight(.semibold))
            .symbolRenderingMode(.hierarchical)
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .glassCapsule()
            .accessibilityHidden(true)  // Announced by AppState.notify.
    }
}

// MARK: - Platform adaptations

extension View {
    /// The primary call to action: Liquid Glass on iOS 26, filled elsewhere. Its title uses the
    /// theme's contrasting color, since a system title stays white on the near-white dark accent.
    @ViewBuilder func prominentButtonStyle() -> some View {
        if #available(iOS 26, *) {
            self.buttonStyle(.glassProminent).foregroundStyle(Zinc.onPrimary)
        } else {
            self.primaryButtonStyle()
        }
    }

    /// A filled button like the desktop's default: near-black with a light title, or near-white
    /// with a dark title in dark appearance.
    func primaryButtonStyle() -> some View {
        buttonStyle(.borderedProminent).foregroundStyle(Zinc.onPrimary)
    }

    @ViewBuilder func glassCapsule() -> some View {
        if #available(iOS 26, *) {
            self.glassEffect(.regular, in: Capsule())
        } else {
            self.background(.regularMaterial, in: Capsule())
                .overlay(Capsule().strokeBorder(.separator, lineWidth: 0.5))
                .shadow(color: .black.opacity(0.12), radius: 12, y: 4)
        }
    }

    /// Pins content below the navigation bar. iOS 26 blends it into the bar's scroll edge.
    @ViewBuilder func pinnedTopBar<Content: View>(@ViewBuilder _ content: () -> Content) -> some View {
        if #available(iOS 26, *) {
            self.safeAreaBar(edge: .top) { content() }
        } else {
            self.safeAreaInset(edge: .top, spacing: 0) {
                content().background(.bar)
            }
        }
    }

    /// Keeps forms and lists at a comfortable reading width on iPad and in landscape.
    func readableWidth(_ maxWidth: CGFloat = 760) -> some View {
        modifier(ReadableWidth(maxWidth: maxWidth))
    }
}

private struct ReadableWidth: ViewModifier {
    let maxWidth: CGFloat
    /// Nil keeps the system’s own list margins when there’s no excess width.
    @State private var margins: Margins?

    struct Margins: Equatable {
        var leading: CGFloat
        var trailing: CGFloat
    }

    func body(content: Content) -> some View {
        content
            .contentMargins(.leading, margins?.leading, for: .scrollContent)
            .contentMargins(.trailing, margins?.trailing, for: .scrollContent)
            .onGeometryChange(for: Margins?.self) { proxy in
                // Scroll content margins are measured from the scroll view's edges, which extend
                // beneath a sidebar or other safe area, so add those insets to center the column.
                let excess = (proxy.size.width - maxWidth) / 2
                guard excess > 20 else { return nil }
                let insets = proxy.safeAreaInsets
                return Margins(
                    leading: (insets.leading + excess).rounded(),
                    trailing: (insets.trailing + excess).rounded())
            } action: {
                margins = $0
            }
    }
}

extension View {
    /// Detents for a short sheet on iPhone. iPad keeps the centered form sheet, where a detent
    /// would leave a tall, mostly empty panel at the bottom of the screen.
    @ViewBuilder func phoneDetents(_ detents: Set<PresentationDetent>) -> some View {
        if UIDevice.current.userInterfaceIdiom == .phone {
            presentationDetents(detents)
        } else {
            self
        }
    }
}

/// Applies the theme's tint to the window, where UIKit chrome such as the tab view's sidebar reads it.
struct WindowTint: UIViewRepresentable {
    func makeUIView(context: Context) -> UIView { TintView() }
    func updateUIView(_ view: UIView, context: Context) {}

    private final class TintView: UIView {
        override func didMoveToWindow() {
            super.didMoveToWindow()
            isUserInteractionEnabled = false
            window?.tintColor = Zinc.windowTint
        }
    }
}

/// Centers content, such as an empty state, in the visible area and scrolls it when it doesn't
/// fit, as in landscape on iPhone or at large text sizes, so no button ends up beneath the tab bar.
struct FittedScroll<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        GeometryReader { proxy in
            ScrollView {
                content.frame(maxWidth: .infinity, minHeight: proxy.size.height)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
    }
}

extension View {
    /// Large titles suit tab roots in compact width. In regular width the tab bar already names the
    /// screen, and a large title would hang at the window edge, apart from content kept to a readable
    /// width, so the title stays inline. On iPadOS 18 and later it yields to the tab bar at the top.
    func tabTitleDisplayMode() -> some View {
        modifier(TabTitleDisplayMode())
    }
}

private struct TabTitleDisplayMode: ViewModifier {
    @Environment(\.horizontalSizeClass) private var sizeClass

    func body(content: Content) -> some View {
        content.toolbarTitleDisplayMode(sizeClass == .regular ? .inline : .automatic)
    }
}

extension View {
    /// Adds a Done button above the keyboard before iOS 26. On iOS 26 the keyboard
    /// toolbar reports invalid frames, so screens dismiss by scrolling, Return or a
    /// navigation bar button instead.
    @ViewBuilder func keyboardDoneButton(_ action: @escaping () -> Void) -> some View {
        if #available(iOS 26, *) {
            self
        } else {
            self.toolbar {
                ToolbarItemGroup(placement: .keyboard) {
                    Spacer()
                    Button("Done", action: action).fontWeight(.semibold)
                }
            }
        }
    }
}

/// An error to present from within a sheet, where the root alert can’t appear.
struct Problem: Identifiable {
    let id = UUID()
    let title: String
    let message: String

    init(_ title: String, _ error: Error) {
        self.title = title
        message = error.localizedDescription
    }
}

extension View {
    func problemAlert(_ problem: Binding<Problem?>) -> some View {
        alert(
            problem.wrappedValue?.title ?? "", isPresented: .isPresent(problem), presenting: problem.wrappedValue
        ) { _ in
            Button("OK", role: .cancel) {}
        } message: { problem in
            Text(problem.message)
        }
    }
}

/// Binds an optional value to an alert or dialog presentation flag.
extension Binding {
    static func isPresent<T: Sendable>(_ value: Binding<T?>) -> Binding<Bool> where Value == Bool {
        Binding(get: { value.wrappedValue != nil }, set: { if !$0 { value.wrappedValue = nil } })
    }
}
