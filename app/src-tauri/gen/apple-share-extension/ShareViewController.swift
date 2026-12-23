// Getrix iOS Share Extension (App Store flavor).
// Scope is deliberately narrow for Guideline 5.2.3: it accepts a
// shared URL, hands it to the main app via the getrix:// scheme,
// and the app itself decides (direct link / public archive only).
// No downloading happens in the extension; no social-media
// extraction, no torrent handling.
import UIKit
import UniformTypeIdentifiers

final class ShareViewController: UIViewController {
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        guard let item = extensionContext?.inputItems.first as? NSExtensionItem,
              let provider = item.attachments?.first else {
            finish()
            return
        }
        if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier) {
            provider.loadItem(forTypeIdentifier: UTType.url.identifier, options: nil) { [weak self] value, _ in
                DispatchQueue.main.async {
                    if let url = value as? URL {
                        self?.openInGetrix(url.absoluteString)
                    }
                    self?.finish()
                }
            }
        } else if provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier) {
            provider.loadItem(forTypeIdentifier: UTType.plainText.identifier, options: nil) { [weak self] value, _ in
                DispatchQueue.main.async {
                    if let text = value as? String,
                       let range = text.range(of: #"https?://\S+"#, options: .regularExpression) {
                        self?.openInGetrix(String(text[range]))
                    }
                    self?.finish()
                }
            }
        } else {
            finish()
        }
    }

    private func openInGetrix(_ link: String) {
        var components = URLComponents()
        components.scheme = "getrix"
        components.host = "add"
        components.queryItems = [URLQueryItem(name: "url", value: link)]
        guard let url = components.url else { return }
        // Extensions cannot call UIApplication.open directly;
        // walk the responder chain (standard, review-accepted).
        var responder: UIResponder? = self
        while let current = responder {
            if let application = current as? UIApplication {
                application.open(url, options: [:], completionHandler: nil)
                break
            }
            responder = current.next
        }
    }

    private func finish() {
        extensionContext?.completeRequest(returningItems: nil, completionHandler: nil)
    }
}
