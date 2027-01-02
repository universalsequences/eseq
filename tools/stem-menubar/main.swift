// Menu bar status for the eseq stem server.
//
// Reads <library>/stem-jobs directly (state.json/request.json per job and the
// server.lock pid), so it works whether or not eseq is open. Build with
// ./build.sh; the library root defaults to the checkout's .local and can be
// overridden with ESEQ_STEM_LIBRARY.
import AppKit

struct Job {
    let dir: URL
    let title: String
    let status: String
    let progress: Double
    let stage: String
    let error: String?
    let created: Double
    let updated: Date
}

struct Snapshot {
    var serverPid: Int32?
    var paused = false
    var jobs: [Job] = []
    func with(_ status: String) -> [Job] { jobs.filter { $0.status == status } }
}

func cleanTitle(_ raw: String) -> String {
    raw.replacingOccurrences(of: "\u{0}", with: "").trimmingCharacters(in: .whitespaces)
}

func readJSON(_ url: URL) -> [String: Any]? {
    guard let data = try? Data(contentsOf: url) else { return nil }
    return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
}

func scan(_ jobsDir: URL) -> Snapshot {
    var snap = Snapshot()
    let lock = jobsDir.appendingPathComponent("server.lock")
    if let text = try? String(contentsOf: lock, encoding: .utf8),
       let pid = Int32(text.trimmingCharacters(in: .whitespacesAndNewlines)), kill(pid, 0) == 0 {
        snap.serverPid = pid
    }
    let fm = FileManager.default
    snap.paused = fm.fileExists(atPath: jobsDir.appendingPathComponent("paused").path)
    guard let entries = try? fm.contentsOfDirectory(at: jobsDir, includingPropertiesForKeys: [.isDirectoryKey]) else {
        return snap
    }
    for dir in entries where (try? dir.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true {
        let stateURL = dir.appendingPathComponent("state.json")
        guard let req = readJSON(dir.appendingPathComponent("request.json")),
              let state = readJSON(stateURL) else { continue }
        let title = cleanTitle((req["title"] as? String) ?? (req["song"] as? String ?? dir.lastPathComponent))
        let updated = (try? fm.attributesOfItem(atPath: stateURL.path)[.modificationDate] as? Date) ?? Date.distantPast
        snap.jobs.append(Job(
            dir: dir,
            title: title,
            status: (state["status"] as? String) ?? "queued",
            progress: (state["progress"] as? Double) ?? 0,
            stage: (state["stage"] as? String) ?? "",
            error: state["error"] as? String,
            created: (req["created_unix_ms"] as? Double) ?? 0,
            updated: updated))
    }
    snap.jobs.sort { ($0.created, $0.dir.lastPathComponent) < ($1.created, $1.dir.lastPathComponent) }
    return snap
}

/// Seconds per song, from the spacing of the last few completions.
func averageJobSeconds(_ done: [Job]) -> Double? {
    let times = done.map(\.updated).sorted().suffix(11)
    guard times.count >= 3, let first = times.first, let last = times.last else { return nil }
    let avg = last.timeIntervalSince(first) / Double(times.count - 1)
    return avg > 0 && avg < 3600 ? avg : nil
}

func duration(_ seconds: Double) -> String {
    let m = Int(seconds / 60)
    return m >= 60 ? "\(m / 60)h \(m % 60)m" : "\(max(m, 1))m"
}

final class App: NSObject, NSApplicationDelegate, NSMenuDelegate {
    let library: URL
    let jobsDir: URL
    let eseq: URL
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    var snap = Snapshot()
    /// Albums being imported, the running import first.
    var imports: [[URL]] = []
    lazy var queueWindow = QueueWindow { [weak self] in self?.refresh() }

    init(library: URL, eseq: URL) {
        self.library = library
        self.jobsDir = library.appendingPathComponent("stem-jobs")
        self.eseq = eseq
    }

    func applicationDidFinishLaunching(_ note: Notification) {
        let menu = NSMenu()
        menu.delegate = self
        item.menu = menu
        refresh()
        Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in self?.refresh() }
    }

    func refresh() {
        snap = scan(jobsDir)
        queueWindow.update(snap)
        let running = snap.with("running").first
        let queued = snap.with("queued").count
        let failed = snap.with("failed").count
        var text = ""
        if snap.paused {
            text = " paused"
            if queued + (running == nil ? 0 : 1) > 0 { text += " · \(queued + (running == nil ? 0 : 1))" }
        } else if let running {
            text = " \(Int(running.progress * 100))%"
            if queued > 0 { text += " · \(queued)" }
        } else if queued > 0 {
            text = " \(queued)"
        }
        if failed > 0 { text += " ⚠︎\(failed)" }
        if !imports.isEmpty { text += " +" }
        if let button = item.button {
            let symbol = snap.serverPid == nil ? "waveform.slash"
                : snap.paused ? "pause.circle"
                : (running == nil ? "waveform" : "waveform.badge.magnifyingglass")
            button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: "Stem server")
            button.image?.isTemplate = true
            button.imagePosition = .imageLeading
            button.attributedTitle = NSAttributedString(string: text, attributes: [
                .font: NSFont.monospacedDigitSystemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)])
            button.toolTip = running.map { "\($0.title) — \($0.stage)" } ?? "Stem server"
        }
    }

    func notify(_ title: String, _ body: String) {
        // osascript keeps this unsigned single-file app free of notification entitlements.
        let script = "display notification \(appleQuote(body)) with title \(appleQuote(title))"
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
        p.arguments = ["-e", script]
        try? p.run()
    }

    func appleQuote(_ s: String) -> String {
        "\"" + s.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"") + "\""
    }

    // Rebuilt each time the menu opens.
    func menuNeedsUpdate(_ menu: NSMenu) {
        snap = scan(jobsDir)
        menu.removeAllItems()
        let queued = snap.with("queued"), running = snap.with("running")
        let done = snap.with("done"), failed = snap.with("failed")

        if let pid = snap.serverPid {
            header(menu, snap.paused ? "Stem server paused (pid \(pid)), GPU free" : "Stem server running (pid \(pid))")
        } else {
            header(menu, "Stem server stopped")
        }
        var summary = "\(queued.count) queued · \(running.count) running · \(done.count) done"
        if !failed.isEmpty { summary += " · \(failed.count) failed" }
        if !snap.paused, let avg = averageJobSeconds(done), !(queued.isEmpty && running.isEmpty) {
            summary += " · ~\(duration(avg * Double(queued.count + running.count))) left"
        }
        header(menu, summary)
        for folders in imports { header(menu, "Importing \(albumNames(folders))…") }

        if !running.isEmpty {
            menu.addItem(.separator())
            header(menu, "Now")
            for job in running {
                add(menu, "\(job.title)", detail: "\(job.stage) \(Int(job.progress * 100))%", dir: job.dir)
            }
        }
        if !queued.isEmpty {
            menu.addItem(.separator())
            header(menu, "Up next")
            for job in queued.prefix(8) { add(menu, job.title, dir: job.dir) }
            if queued.count > 8 { action(menu, "Show All \(queued.count)…", #selector(showQueue)) }
        }
        if !failed.isEmpty {
            menu.addItem(.separator())
            header(menu, "Failed")
            for job in failed.suffix(8) { add(menu, "⚠︎ " + job.title, detail: job.error, dir: job.dir) }
        }
        let recent = done.sorted { $0.updated > $1.updated }.prefix(6)
        if !recent.isEmpty {
            menu.addItem(.separator())
            header(menu, "Recently done")
            for job in recent { add(menu, "✓ " + job.title, dir: job.dir) }
        }

        menu.addItem(.separator())
        // The import goes to this checkout's library, so it is only offered
        // when that is the one being shown.
        if library.standardizedFileURL.path == URL(fileURLWithPath: defaultLibrary).standardizedFileURL.path {
            action(menu, "Queue Album…", #selector(queueAlbum), key: "o")
        }
        action(menu, "Show Queue…", #selector(showQueue), key: "l")
        action(menu, snap.paused ? "Resume Splitting" : "Pause Splitting", #selector(togglePause), key: "p")
        if snap.serverPid == nil {
            action(menu, "Start Server", #selector(startServer))
        } else {
            action(menu, "Stop Server", #selector(stopServer))
        }
        action(menu, "Open Server Log", #selector(openLog))
        action(menu, "Open Jobs Folder", #selector(openJobs))
        menu.addItem(.separator())
        action(menu, "Quit", #selector(quit), key: "q")
    }

    func header(_ menu: NSMenu, _ title: String) {
        let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        item.isEnabled = false
        menu.addItem(item)
    }

    func add(_ menu: NSMenu, _ title: String, detail: String? = nil, dir: URL) {
        let shown = title.count > 60 ? String(title.prefix(57)) + "…" : title
        let item = NSMenuItem(title: shown, action: #selector(reveal(_:)), keyEquivalent: "")
        item.target = self
        item.representedObject = dir
        if let detail, !detail.isEmpty {
            let s = NSMutableAttributedString(string: shown + "  ")
            s.append(NSAttributedString(string: detail.count > 80 ? String(detail.prefix(77)) + "…" : detail,
                                        attributes: [.foregroundColor: NSColor.secondaryLabelColor]))
            item.attributedTitle = s
        }
        item.toolTip = title
        menu.addItem(item)
    }

    func action(_ menu: NSMenu, _ title: String, _ sel: Selector, key: String = "") {
        let item = NSMenuItem(title: title, action: sel, keyEquivalent: key)
        item.target = self
        menu.addItem(item)
    }

    @objc func reveal(_ sender: NSMenuItem) {
        guard let dir = sender.representedObject as? URL else { return }
        NSWorkspace.shared.activateFileViewerSelecting([dir])
    }

    func albumNames(_ folders: [URL]) -> String {
        folders.count == 1 ? folders[0].lastPathComponent : "\(folders.count) albums"
    }

    @objc func queueAlbum() {
        let panel = NSOpenPanel()
        panel.message = "Choose album folders to import and split into stems"
        panel.prompt = "Queue"
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = true
        NSApp.activate(ignoringOtherApps: true)
        guard panel.runModal() == .OK, !panel.urls.isEmpty else { return }
        let folders = panel.urls
        let songs = audioFileCount(folders)
        if songs == 0 {
            showAlert("No songs found", "There are no audio files in \(albumNames(folders)). If the album is a zip, unzip it first.")
            return
        }
        // The import looks in subfolders too: catch picking all of Downloads.
        if songs > 60 && !confirm("Queue \(songs) songs?", "\(albumNames(folders)): \(songs) audio files, counting subfolders.") {
            return
        }
        imports.append(folders)
        if imports.count == 1 { runNextImport() }
        refresh()
    }

    /// Run the first waiting import. One at a time: they write one library.
    func runNextImport() {
        guard let folders = imports.first else { return }
        let p = Process()
        p.executableURL = eseq
        p.arguments = ["samples", "import", "--stems", "--no-wait"] + folders.map(\.path)
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = pipe
        p.standardInput = FileHandle.nullDevice
        DispatchQueue.global(qos: .utility).async {
            var output = ""
            var ok = false
            do {
                try p.run()
                output = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
                p.waitUntilExit()
                ok = p.terminationStatus == 0
            } catch {
                output = "Could not run \(p.executableURL?.path ?? "eseq"): \(error.localizedDescription)"
            }
            DispatchQueue.main.async { self.importFinished(folders, ok: ok, output: output) }
        }
    }

    func importFinished(_ folders: [URL], ok: Bool, output: String) {
        imports.removeFirst()
        runNextImport()
        refresh()
        let lines = output.split(separator: "\n")
        let queued = lines.filter { $0.hasPrefix("queued ") }.count
        let already = lines.filter { $0.hasPrefix("already queued or done") }.count
        if !ok || queued + already == 0 {
            showAlert("Could not queue \(albumNames(folders))", String(output.suffix(600)))
            return
        }
        var body = "\(queued) song\(queued == 1 ? "" : "s") queued"
        if already > 0 { body += ", \(already) already queued or done" }
        // "imported 3 sample(s) into …, skipped 0 duplicate(s), 1 failed"
        if let summary = lines.first(where: { $0.hasPrefix("imported ") }),
           let failed = summary.split(separator: ",").last?.split(separator: " ").first.flatMap({ Int($0) }), failed > 0 {
            body += ", \(failed) could not be imported"
        }
        if snap.paused { body += ". Splitting is paused." }
        notify(albumNames(folders), body)
    }

    /// Counts what `eseq samples import` would pick up (`sample_import.rs`).
    func audioFileCount(_ folders: [URL]) -> Int {
        let audio: Set<String> = ["wav", "aif", "aiff", "mp3", "flac"]
        var count = 0
        for folder in folders {
            let files = FileManager.default.enumerator(
                at: folder, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])
            while let file = files?.nextObject() as? URL {
                if audio.contains(file.pathExtension.lowercased()) { count += 1 }
            }
        }
        return count
    }

    func showAlert(_ title: String, _ detail: String) {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = detail
        NSApp.activate(ignoringOtherApps: true)
        alert.runModal()
    }

    func confirm(_ title: String, _ detail: String) -> Bool {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = detail
        alert.addButton(withTitle: "Queue")
        alert.addButton(withTitle: "Cancel")
        NSApp.activate(ignoringOtherApps: true)
        return alert.runModal() == .alertFirstButtonReturn
    }

    @objc func showQueue() { queueWindow.show(scan(jobsDir)) }

    @objc func startServer() {
        // Detached via nohup so the server outlives this app, logging where `eseq` does.
        let log = jobsDir.appendingPathComponent("server.log").path
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/bin/sh")
        p.arguments = ["-c", "nohup \"$0\" stems serve --library \"$1\" >> \"$2\" 2>&1 &", eseq.path, library.path, log]
        p.currentDirectoryURL = eseq.deletingLastPathComponent()
        do { try p.run() } catch { notify("Stem server", "could not start \(eseq.path): \(error)") }
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { self.refresh() }
    }

    @objc func togglePause() {
        let marker = jobsDir.appendingPathComponent("paused")
        if snap.paused {
            try? FileManager.default.removeItem(at: marker)
        } else {
            FileManager.default.createFile(atPath: marker.path, contents: Data())
        }
        refresh()
    }

    @objc func stopServer() {
        guard let pid = snap.serverPid else { return }
        // The split runs in its own process group under the server; stop it
        // too (waking it first if paused) so it does not finish unattended.
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/pgrep")
        p.arguments = ["-P", String(pid)]
        let pipe = Pipe()
        p.standardOutput = pipe
        try? p.run()
        p.waitUntilExit()
        let children = String(data: pipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
        kill(pid, SIGTERM)
        for child in children.split(separator: "\n").compactMap({ Int32($0) }) {
            kill(-child, SIGCONT)
            kill(-child, SIGTERM)
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { self.refresh() }
    }

    @objc func openLog() { NSWorkspace.shared.open(jobsDir.appendingPathComponent("server.log")) }
    @objc func openJobs() { NSWorkspace.shared.open(jobsDir) }
    @objc func quit() { NSApp.terminate(nil) }
}

let env = ProcessInfo.processInfo.environment
let library = URL(fileURLWithPath: env["ESEQ_STEM_LIBRARY"] ?? defaultLibrary)
let eseqBin = URL(fileURLWithPath: env["ESEQ_BIN"] ?? defaultEseq)
let app = NSApplication.shared
let delegate = App(library: library, eseq: eseqBin)
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
