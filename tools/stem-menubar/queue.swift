// The queue window: every waiting song, to drag into order or remove.
//
// The server runs queued jobs by `created_unix_ms`, reading each waiting
// request again before it picks one, so a new order is new timestamps. A
// removed job's folder goes to the Trash.
import AppKit

func isQueued(_ dir: URL) -> Bool {
    (readJSON(dir.appendingPathComponent("state.json"))?["status"] as? String) == "queued"
}

/// Give `jobs` (in the order wanted) their own timestamps back in that order.
func writeOrder(_ jobs: [Job]) throws {
    var last = -Double.infinity
    for (job, time) in zip(jobs, jobs.map(\.created).sorted()) {
        // Strictly increasing: songs queued in the same millisecond tie.
        last = max(time, last + 1)
        if job.created == last || !isQueued(job.dir) { continue }
        let url = job.dir.appendingPathComponent("request.json")
        guard var request = readJSON(url) else { continue }
        request["created_unix_ms"] = Int64(last)
        try JSONSerialization.data(withJSONObject: request, options: [.prettyPrinted, .sortedKeys])
            .write(to: url, options: .atomic)
    }
}

final class QueueTable: NSTableView {
    var onDelete: () -> Void = {}
    override func keyDown(with event: NSEvent) {
        // Delete and forward delete.
        if event.keyCode == 51 || event.keyCode == 117 { onDelete() } else { super.keyDown(with: event) }
    }
}

final class QueueWindow: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    private static let rowType = NSPasteboard.PasteboardType("dev.eseq.stemmenu.row")
    private let window = NSWindow(
        contentRect: NSRect(x: 0, y: 0, width: 520, height: 560),
        styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: true)
    private let table = QueueTable()
    private let status = NSTextField(labelWithString: "")
    private lazy var topButton = NSButton(title: "Move to Top", target: self, action: #selector(moveToTop))
    private lazy var removeButton = NSButton(title: "Remove", target: self, action: #selector(removeSelected))
    private var jobs: [Job] = []
    private var dragging = false
    private let changed: () -> Void

    /// `changed` runs after the queue on disk was edited here.
    init(changed: @escaping () -> Void) {
        self.changed = changed
        super.init()
        window.title = "Stem Queue"
        window.isReleasedWhenClosed = false

        let column = NSTableColumn(identifier: .init("song"))
        column.resizingMask = .autoresizingMask
        table.addTableColumn(column)
        table.headerView = nil
        table.rowHeight = 24
        table.usesAlternatingRowBackgroundColors = true
        table.allowsMultipleSelection = true
        table.dataSource = self
        table.delegate = self
        table.registerForDraggedTypes([Self.rowType])
        table.onDelete = { [weak self] in self?.removeSelected() }

        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        status.textColor = .secondaryLabelColor
        status.lineBreakMode = .byTruncatingTail
        status.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let hint = NSTextField(labelWithString: "Drag to reorder")
        hint.textColor = .secondaryLabelColor
        let bar = NSStackView(views: [hint, NSView(), topButton, removeButton])
        let stack = NSStackView(views: [status, scroll, bar])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.edgeInsets = NSEdgeInsets(top: 12, left: 12, bottom: 12, right: 12)
        window.contentView = stack
        for view in [scroll, bar] {
            view.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -24).isActive = true
        }
        window.center()
    }

    func show(_ snap: Snapshot) {
        update(snap, always: true)
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
    }

    func update(_ snap: Snapshot, always: Bool = false) {
        guard always || window.isVisible, !dragging else { return }
        let queued = snap.with("queued")
        let count = "\(queued.count) waiting"
        if snap.paused {
            status.stringValue = "\(count) · paused"
        } else if let running = snap.with("running").first {
            status.stringValue = "\(count) · now: \(running.title), \(running.stage) \(Int(running.progress * 100))%"
        } else {
            status.stringValue = count
        }
        if always || queued.map(\.dir) != jobs.map(\.dir) {
            let kept = Set(selected.map(\.dir))
            jobs = queued
            table.reloadData()
            select { kept.contains($0.dir) }
        } else {
            jobs = queued
        }
        updateButtons()
    }

    private var selected: [Job] { table.selectedRowIndexes.filter { $0 < jobs.count }.map { jobs[$0] } }

    private func select(_ wanted: (Job) -> Bool) {
        table.selectRowIndexes(IndexSet(jobs.indices.filter { wanted(jobs[$0]) }), byExtendingSelection: false)
    }

    private func updateButtons() {
        topButton.isEnabled = !selected.isEmpty
        removeButton.isEnabled = !selected.isEmpty
        removeButton.title = selected.count > 1 ? "Remove \(selected.count)" : "Remove"
    }

    /// Put the jobs at `rows` before the row now at `target`.
    private func move(_ rows: IndexSet, before target: Int) {
        let moved = rows.map { jobs[$0] }
        var order = jobs.indices.filter { !rows.contains($0) }.map { jobs[$0] }
        order.insert(contentsOf: moved, at: target - rows.count(in: 0..<target))
        do { try writeOrder(order) } catch { NSAlert(error: error).runModal() }
        let dirs = Set(moved.map(\.dir))
        jobs = order
        table.reloadData()
        select { dirs.contains($0.dir) }
        changed()
    }

    @objc private func moveToTop() {
        guard !selected.isEmpty else { return }
        move(table.selectedRowIndexes, before: 0)
        table.scrollRowToVisible(0)
    }

    @objc private func removeSelected() {
        // One that has started since is left alone.
        for job in selected where isQueued(job.dir) {
            do { try FileManager.default.trashItem(at: job.dir, resultingItemURL: nil) } catch {
                NSAlert(error: error).runModal()
                break
            }
        }
        table.deselectAll(nil)
        changed()
    }

    func numberOfRows(in tableView: NSTableView) -> Int { jobs.count }

    func tableView(_ tableView: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
        let text = NSTextField(labelWithString: "\(row + 1).  \(jobs[row].title)")
        text.lineBreakMode = .byTruncatingTail
        text.toolTip = jobs[row].title
        let cell = NSTableCellView()
        cell.addSubview(text)
        cell.textField = text
        text.translatesAutoresizingMaskIntoConstraints = false
        NSLayoutConstraint.activate([
            text.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 4),
            text.trailingAnchor.constraint(lessThanOrEqualTo: cell.trailingAnchor, constant: -4),
            text.centerYAnchor.constraint(equalTo: cell.centerYAnchor)])
        return cell
    }

    func tableViewSelectionDidChange(_ note: Notification) { updateButtons() }

    func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int) -> NSPasteboardWriting? {
        let item = NSPasteboardItem()
        item.setString(String(row), forType: Self.rowType)
        return item
    }

    // The rows hold still during a drag, so the row numbers stay true.
    func tableView(_ tableView: NSTableView, draggingSession: NSDraggingSession, willBeginAt: NSPoint, forRowIndexes: IndexSet) {
        dragging = true
    }

    func tableView(_ tableView: NSTableView, draggingSession: NSDraggingSession, endedAt: NSPoint, operation: NSDragOperation) {
        dragging = false
        changed()
    }

    func tableView(_ tableView: NSTableView, validateDrop info: NSDraggingInfo, proposedRow row: Int,
                   proposedDropOperation op: NSTableView.DropOperation) -> NSDragOperation {
        op == .above && info.draggingSource as? NSTableView === tableView ? .move : []
    }

    func tableView(_ tableView: NSTableView, acceptDrop info: NSDraggingInfo, row: Int,
                   dropOperation: NSTableView.DropOperation) -> Bool {
        let rows = (info.draggingPasteboard.pasteboardItems ?? [])
            .compactMap { $0.string(forType: Self.rowType).flatMap { Int($0) } }
        guard !rows.isEmpty else { return false }
        move(IndexSet(rows), before: row)
        return true
    }
}
