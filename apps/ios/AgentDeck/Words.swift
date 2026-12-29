import Foundation

/// The language of the app on the Mac, once known; the iPhone's before.
enum Words {
    static var english = Locale.preferredLanguages.first?.hasPrefix("fr") != true
}

func t(_ french: String, _ english: String) -> String { Words.english ? english : french }

/// "3 min", "2 h", "4 j".
func ago(_ ms: Int64, now: Date = .now) -> String {
    let s = max(0, Int(now.timeIntervalSince1970) - Int(ms / 1000))
    switch s {
    case ..<60: return t("à l'instant", "now")
    case ..<3600: return "\(s / 60) min"
    case ..<86400: return "\(s / 3600) h"
    default: return "\(s / 86400) \(t("j", "d"))"
    }
}
