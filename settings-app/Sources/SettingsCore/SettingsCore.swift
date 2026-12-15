import Darwin
import Foundation

public enum SettingsCore {
    public static let settingsFileName = "settings.json"
    public static let settingsTempFileName = "settings.json.tmp"
    public static let userDictionaryFileName = "user_dictionary.json"
    public static let userDictionaryTempFileName = "user_dictionary.json.tmp"
    public static let historyFileName = "history.json"
    /// The input method this settings app belongs to: the everyday build or
    /// the development build ("Kajiki Dev"). `scripts/build-settings-app.sh`
    /// writes both values into Info.plist; without them (the checks, a bare
    /// `swift run`) the everyday build's are used.
    public static let inputMethodID = infoString("KajikiInputMethodID", default: "io.github.salmonshake.inputmethod.Kajiki") {
        $0.hasPrefix("io.github.salmonshake.inputmethod.Kajiki") && !$0.contains("/")
    }
    public static let dataName = infoString("KajikiDataName", default: "Kajiki") {
        !$0.isEmpty && $0.count <= 64 && $0 != "." && $0 != ".."
            && !$0.contains("/") && !$0.contains(":") && !$0.contains("\0")
    }
    public static let settingsChangedNotification = Notification.Name("\(inputMethodID).SettingsChanged")

    private static func infoString(_ key: String, default value: String, valid: (String) -> Bool) -> String {
        guard let found = Bundle.main.object(forInfoDictionaryKey: key) as? String, valid(found) else {
            return value
        }
        return found
    }

    public static func defaultDirectoryURL(fileManager: FileManager = .default) -> URL {
        let appSupport = fileManager.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? fileManager.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support", isDirectory: true)
        return appSupport.appendingPathComponent(dataName, isDirectory: true)
    }

    /// Creates `dir` (user-only) if missing. An existing one must be a real
    /// directory owned by this user; its permissions are tightened to 0700.
    static func ensurePrivateDirectory(_ dir: URL, fileManager: FileManager) throws {
        var info = stat()
        if lstat(dir.path, &info) != 0 {
            guard errno == ENOENT else { throw posixError() }
            try fileManager.createDirectory(
                at: dir,
                withIntermediateDirectories: true,
                attributes: [.posixPermissions: 0o700]
            )
            return
        }
        guard (info.st_mode & S_IFMT) == S_IFDIR, info.st_uid == getuid() else {
            throw POSIXError(.EPERM)
        }
        if (info.st_mode & 0o077) != 0, chmod(dir.path, 0o700) != 0 {
            throw posixError()
        }
    }

    /// Writes `data` to a new file at `url`, readable by the user only, and
    /// flushes it. A stale file (or link) at `url` is removed first, and the
    /// new file is created exclusively without following links, so a planted
    /// symlink cannot redirect the write.
    static func writePrivately(_ data: Data, to url: URL) throws {
        if unlink(url.path) != 0, errno != ENOENT {
            throw posixError()
        }
        let fd = open(url.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw posixError() }
        defer { close(fd) }
        try data.withUnsafeBytes { (buffer: UnsafeRawBufferPointer) in
            guard let base = buffer.baseAddress else { return }
            var offset = 0
            while offset < buffer.count {
                let n = write(fd, base + offset, buffer.count - offset)
                if n < 0 {
                    if errno == EINTR { continue }
                    throw posixError()
                }
                offset += n
            }
        }
        if fsync(fd) != 0 { throw posixError() }
    }

    /// Largest files that are read; the same limits as the input method.
    static let maxSettingsFileBytes = 1024 * 1024
    static let maxUserDictionaryFileBytes = 32 * 1024 * 1024
    static let maxHistoryFileBytes = 64 * 1024 * 1024

    /// Reads the regular file at `url`, at most `maxBytes` of it. Anything
    /// that is not a regular file is refused (a FIFO would block the app for
    /// ever) and so is a larger file, rather than reading it into memory.
    static func readBounded(_ url: URL, maxBytes: Int) throws -> Data {
        // O_NONBLOCK: opening a FIFO returns at once instead of waiting for a
        // writer. It has no effect on reading a regular file.
        let fd = open(url.path, O_RDONLY | O_CLOEXEC | O_NONBLOCK)
        guard fd >= 0 else { throw posixError() }
        defer { close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0 else { throw posixError() }
        guard (info.st_mode & S_IFMT) == S_IFREG else { throw POSIXError(.EINVAL) }
        guard info.st_size <= off_t(maxBytes) else { throw POSIXError(.EFBIG) }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 64 * 1024)
        while true {
            let n = read(fd, &buffer, buffer.count)
            if n < 0 {
                if errno == EINTR { continue }
                throw posixError()
            }
            if n == 0 { break }
            data.append(buffer, count: n)
            guard data.count <= maxBytes else { throw POSIXError(.EFBIG) }
        }
        return data
    }

    static func posixError() -> POSIXError {
        POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
    }

    public static func load(from directory: URL? = nil, fileManager: FileManager = .default) -> SettingsDocument {
        let dir = directory ?? defaultDirectoryURL(fileManager: fileManager)
        let fileURL = dir.appendingPathComponent(settingsFileName)
        guard let data = try? readBounded(fileURL, maxBytes: maxSettingsFileBytes) else {
            return SettingsDocument()
        }
        return decodeDocument(from: data)
    }

    public static func decodeDocument(from data: Data) -> SettingsDocument {
        let decoder = JSONDecoder()
        guard let settings = try? decoder.decode(Settings.self, from: data).normalized(),
              let rawObject = try? decoder.decode([String: JSONValue].self, from: data) else {
            return SettingsDocument()
        }
        let knownKeys = Set(Settings.CodingKeys.allCases.map(\.rawValue))
        let unknown = rawObject.filter { !knownKeys.contains($0.key) }
        return SettingsDocument(settings: settings, unknownFields: unknown)
    }

    public static func encodeDocument(_ document: SettingsDocument) throws -> Data {
        let encoder = JSONEncoder()
        let settingsData = try encoder.encode(document.settings.normalized())
        var merged = try JSONDecoder().decode([String: JSONValue].self, from: settingsData)
        for (key, value) in document.unknownFields where merged[key] == nil {
            merged[key] = value
        }
        let prettyEncoder = JSONEncoder()
        prettyEncoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        var data = try prettyEncoder.encode(merged)
        data.append(0x0A)
        return data
    }

    public static func save(
        _ document: SettingsDocument,
        to directory: URL? = nil,
        fileManager: FileManager = .default,
        notify: (() -> Void)? = nil
    ) throws {
        let dir = directory ?? defaultDirectoryURL(fileManager: fileManager)
        try ensurePrivateDirectory(dir, fileManager: fileManager)
        let data = try encodeDocument(document)
        let tmpURL = dir.appendingPathComponent(settingsTempFileName)
        let targetURL = dir.appendingPathComponent(settingsFileName)
        try writePrivately(data, to: tmpURL)
        if Darwin.rename(tmpURL.path, targetURL.path) != 0 {
            let err = POSIXErrorCode(rawValue: errno) ?? .EIO
            throw POSIXError(err)
        }
        if let notify {
            notify()
        } else {
            postSettingsChangedNotification()
        }
    }

    public static func postSettingsChangedNotification() {
        DistributedNotificationCenter.default().postNotificationName(
            settingsChangedNotification,
            object: nil,
            userInfo: nil,
            deliverImmediately: true
        )
    }

    private struct HistoryHeader: Decodable {
        let reset_seq: UInt64?
    }

    private static let historyBinaryMagic = Array("RMZCHIST".utf8)
    private static let historyBinaryMagicLength = 8
    private static let historyBinaryVersionLength = 4
    private static let historyBinaryResetSeqOffset = 12
    private static let historyBinaryHeaderLength = 20

    private static func decodeHistoryBinaryResetSeq(from data: Data) -> UInt64? {
        guard data.count >= historyBinaryHeaderLength else {
            return nil
        }
        let bytes = Array(data.prefix(historyBinaryHeaderLength))
        guard Array(bytes[0..<historyBinaryMagicLength]) == historyBinaryMagic else {
            return nil
        }
        var version: UInt32 = 0
        for index in 0..<historyBinaryVersionLength {
            version |= UInt32(bytes[historyBinaryMagicLength + index]) << UInt32(index * 8)
        }
        // 1: plain snapshot; 2: encrypted snapshot (reset_seq stays in the clear
        // at the same offset so it can be read without the key).
        guard version == 1 || version == 2 else {
            return nil
        }
        var seq: UInt64 = 0
        for index in 0..<8 {
            seq |= UInt64(bytes[historyBinaryResetSeqOffset + index]) << UInt64(index * 8)
        }
        return seq
    }

    public static func readHistoryResetSeq(from directory: URL? = nil, fileManager: FileManager = .default) -> UInt64 {
        let dir = directory ?? defaultDirectoryURL(fileManager: fileManager)
        let historyURL = dir.appendingPathComponent(historyFileName)
        guard let data = try? readBounded(historyURL, maxBytes: maxHistoryFileBytes) else {
            return 0
        }
        if let seq = decodeHistoryBinaryResetSeq(from: data) {
            return seq
        }
        guard let header = try? JSONDecoder().decode(HistoryHeader.self, from: data),
              let seq = header.reset_seq else {
            return 0
        }
        return seq
    }

    public static func nextResetHistorySeq(
        current: UInt64,
        directory: URL? = nil,
        fileManager: FileManager = .default
    ) -> UInt64 {
        let historySeq = readHistoryResetSeq(from: directory, fileManager: fileManager)
        return max(current, historySeq) + 1
    }

    public static func loadUserDictionary(
        from directory: URL? = nil,
        fileManager: FileManager = .default
    ) -> UserDictionaryLoadResult {
        let dir = directory ?? defaultDirectoryURL(fileManager: fileManager)
        let fileURL = dir.appendingPathComponent(userDictionaryFileName)
        if !fileManager.fileExists(atPath: fileURL.path) {
            return UserDictionaryLoadResult(document: UserDictionaryDocument(), error: nil)
        }
        let data: Data
        do {
            data = try readBounded(fileURL, maxBytes: maxUserDictionaryFileBytes)
        } catch {
            return UserDictionaryLoadResult(document: UserDictionaryDocument(), error: .readFailed)
        }
        guard let document = decodeUserDictionaryDocument(from: data) else {
            return UserDictionaryLoadResult(document: UserDictionaryDocument(), error: .invalidFormat)
        }
        return UserDictionaryLoadResult(document: document, error: nil)
    }

    public static func decodeUserDictionaryDocument(from data: Data) -> UserDictionaryDocument? {
        let decoder = JSONDecoder()
        guard let rawDictionary = try? decoder.decode(UserDictionary.self, from: data),
              let rawObject = try? decoder.decode([String: JSONValue].self, from: data) else {
            return nil
        }
        let knownKeys = Set(UserDictionary.CodingKeys.allCases.map(\.rawValue))
        let unknown = rawObject.filter { !knownKeys.contains($0.key) }
        return UserDictionaryDocument(dictionary: rawDictionary.sanitized(), unknownFields: unknown)
    }

    public static func encodeUserDictionaryDocument(_ document: UserDictionaryDocument) throws -> Data {
        let encoder = JSONEncoder()
        let dictData = try encoder.encode(document.dictionary.sanitized())
        var merged = try JSONDecoder().decode([String: JSONValue].self, from: dictData)
        for (key, value) in document.unknownFields where merged[key] == nil {
            merged[key] = value
        }
        let prettyEncoder = JSONEncoder()
        prettyEncoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        var data = try prettyEncoder.encode(merged)
        data.append(0x0A)
        return data
    }

    public static func saveUserDictionary(
        _ document: UserDictionaryDocument,
        to directory: URL? = nil,
        fileManager: FileManager = .default,
        notify: (() -> Void)? = nil
    ) throws {
        let dir = directory ?? defaultDirectoryURL(fileManager: fileManager)
        try ensurePrivateDirectory(dir, fileManager: fileManager)
        let data = try encodeUserDictionaryDocument(document)
        let tmpURL = dir.appendingPathComponent(userDictionaryTempFileName)
        let targetURL = dir.appendingPathComponent(userDictionaryFileName)
        try writePrivately(data, to: tmpURL)
        if Darwin.rename(tmpURL.path, targetURL.path) != 0 {
            let err = POSIXErrorCode(rawValue: errno) ?? .EIO
            throw POSIXError(err)
        }
        if let notify {
            notify()
        } else {
            postSettingsChangedNotification()
        }
    }
}
