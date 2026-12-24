using System.Globalization;
using System.Text;
using System.Text.RegularExpressions;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Diagnostics;

/// <summary>The instructions in the folder: docs/agents of the version that is installed, shipped beside the manager.</summary>
public sealed record AgentGuidance(string Start, string Diagnose)
{
    /// <summary>The folder beside the manager's executable they are in.</summary>
    public const string FolderName = "agents";

    /// <summary>Reads both; a missing or empty one is an error, since a folder without rules must not reach an agent.</summary>
    public static AgentGuidance Load(string directory)
    {
        string Read(string name)
        {
            var path = Path.Combine(directory, name);
            var text = File.ReadAllText(path);
            return string.IsNullOrWhiteSpace(text) ? throw new InvalidDataException($"{path} is empty") : text;
        }

        return new AgentGuidance(Read("start.md"), Read("diagnose.md"));
    }
}

/// <summary>One file of the folder; <paramref name="Text"/> is null for a picture.</summary>
public sealed record AgentFile(string Name, byte[] Bytes, string? Text);

/// <summary>
/// The folder an app problem is given to the user's own agent in (ADR 0280).
/// Its texts come from the payload of a report, so after the same redaction,
/// and from nothing else: this class reads no log and no app data. The files
/// are made in memory; <see cref="Preview"/> shows them and
/// <see cref="Create"/> writes the same ones.
/// </summary>
public sealed partial class AgentFolder
{
    /// <summary>Folders without anything of the user's that are kept; older ones go when a new one is made.</summary>
    public const int KeepUntouched = 10;

    /// <summary>Missing functions listed at most, as in a saved report.</summary>
    public const int MaxMissing = 100;

    /// <summary>The start of the name of a folder that is still being written.</summary>
    internal const string UnfinishedPrefix = "unfinished-";

    /// <summary>What an agent that reads only CLAUDE.md needs.</summary>
    private const string Pointer = "@AGENTS.md\n";

    /// <summary>
    /// The longest part of the package name in the folder's name: a copy of
    /// the source inside the folder must stay below Windows' path limit.
    /// </summary>
    private const int MaxNamePart = 60;

    private static readonly TimeSpan UnfinishedAge = TimeSpan.FromHours(1);

    private readonly string _name;
    private readonly DateTime _madeUtc;

    private AgentFolder(string name, DateTime madeUtc, IReadOnlyList<AgentFile> files) => (_name, _madeUtc, Files) = (name, madeUtc, files);

    /// <summary>Everything the folder gets, the evidence first.</summary>
    public IReadOnlyList<AgentFile> Files { get; }

    /// <summary>
    /// The files for <paramref name="payload"/>, whose texts are redacted.
    /// <paramref name="missing"/> are the app's counters as sysd has them
    /// (null: they could not be read); they are redacted here.
    /// </summary>
    public static AgentFolder Compose(
        ReportPayload payload,
        IReadOnlyList<MissingFunction>? missing,
        IReadOnlyList<ReportPicture> pictures,
        RedactionContext redaction,
        AgentGuidance guidance,
        DateTimeOffset now)
    {
        var made = now.UtcDateTime;
        made = new DateTime(made.Ticks - (made.Ticks % TimeSpan.TicksPerSecond), DateTimeKind.Utc);
        var files = new List<AgentFile>();
        void Add(string name, string text)
        {
            text = text.Trim('\n', ' ');
            if (text.Length > 0)
            {
                text += "\n";
                files.Add(new AgentFile(name, new UTF8Encoding(false).GetBytes(text), text));
            }
        }

        Add("facts.md", Facts(payload, missing, pictures.Count, made));
        Add("description.txt", Evidence(payload.Description, redaction));
        Add("crash.txt", Evidence(payload.Crash, redaction));
        Add("missing-functions.txt", MissingText(missing, redaction));
        Add("log.txt", Evidence(payload.Log, redaction));
        for (var i = 0; i < pictures.Count; i++)
        {
            files.Add(new AgentFile("pictures/" + ReportPictures.FileName(pictures[i], i), pictures[i].Bytes, null));
        }

        Add("AGENTS.md", guidance.Start.ReplaceLineEndings("\n"));
        Add("CLAUDE.md", Pointer);
        Add("diagnose.md", guidance.Diagnose.ReplaceLineEndings("\n"));
        return new AgentFolder($"{NamePart(payload.Package)} {now.ToString("yyyy-MM-dd HHmmss", CultureInfo.InvariantCulture)}", made, files);
    }

    /// <summary>All files with their sizes, then every text as it is written.</summary>
    public string Preview()
    {
        var b = new StringBuilder();
        foreach (var f in Files)
        {
            b.Append(CultureInfo.InvariantCulture, $"{f.Name} ({f.Bytes.Length:N0} bytes)\n");
        }

        foreach (var f in Files.Where(f => f.Text is not null))
        {
            b.Append(CultureInfo.InvariantCulture, $"\n===== {f.Name} =====\n{f.Text}");
        }

        return b.ToString();
    }

    /// <summary>
    /// Writes the folder into <paramref name="parent"/> and returns its path.
    /// It gets its name only once it is complete; when something fails,
    /// nothing is left and the exception says why.
    /// </summary>
    public string Create(string parent) => Create(parent, File.WriteAllBytes);

    /// <summary>The same with another way to write a file (tests: a disk that fills up).</summary>
    internal string Create(string parent, Action<string, byte[]> write)
    {
        parent = Path.GetFullPath(parent);
        Directory.CreateDirectory(parent);
        var work = Path.Combine(parent, UnfinishedPrefix + Guid.NewGuid().ToString("N"));
        string made;
        try
        {
            Directory.CreateDirectory(work);
            foreach (var f in Files)
            {
                var path = Path.Combine(work, f.Name.Replace('/', Path.DirectorySeparatorChar));
                Directory.CreateDirectory(Path.GetDirectoryName(path)!);
                write(path, f.Bytes);
                // One time for all: a file with another one was changed since.
                File.SetLastWriteTimeUtc(path, _madeUtc);
            }

            made = GiveName(work, parent);
        }
        catch
        {
            Quietly(() => Directory.Delete(work, recursive: true));
            throw;
        }

        Quietly(() => Tidy(parent, made));
        return made;
    }

    private string GiveName(string work, string parent)
    {
        var failures = 0;
        for (var number = 1; ;)
        {
            var target = Path.Combine(parent, number == 1 ? _name : $"{_name} ({number.ToString(CultureInfo.InvariantCulture)})");
            if (Path.Exists(target))
            {
                number++;
                continue;
            }

            try
            {
                // Fails when the name was taken meanwhile: never into another folder.
                Directory.Move(work, target);
                return target;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException && ++failures < 10)
            {
                // Taken meanwhile, or a virus scanner still reads a new file.
                Thread.Sleep(100);
            }
        }
    }

    /// <summary>
    /// Keeps <paramref name="parent"/> from growing without end: of the
    /// folders in which nothing was added or changed, only the newest
    /// <see cref="KeepUntouched"/> stay. One with a diagnosis, or anything
    /// else that is not as it was written, is never removed.
    /// </summary>
    private static void Tidy(string parent, string made)
    {
        var folders = new DirectoryInfo(parent).GetDirectories();
        foreach (var d in folders.Where(d => UnfinishedName().IsMatch(d.Name) && d.CreationTimeUtc < DateTime.UtcNow - UnfinishedAge))
        {
            // Left by a manager that was ended in the middle.
            Quietly(() => d.Delete(recursive: true));
        }

        var untouched = folders
            .Where(d => FinishedName().IsMatch(d.Name) && !string.Equals(d.FullName, made, StringComparison.OrdinalIgnoreCase))
            .Select(d => (Folder: d, Files: Untouched(d)))
            .Where(d => d.Files is not null)
            .OrderByDescending(d => d.Files![0].LastWriteTimeUtc)
            .ThenByDescending(d => d.Folder.CreationTimeUtc)
            .Skip(KeepUntouched - 1);
        foreach (var (folder, _) in untouched.ToList())
        {
            Quietly(() =>
            {
                // Out of reach first, which fails while a program uses it; then
                // looked at again, for what came into it just now.
                var name = folder.FullName;
                folder.MoveTo(Path.Combine(parent, UnfinishedPrefix + Guid.NewGuid().ToString("N")));
                if (Untouched(folder) is null)
                {
                    folder.MoveTo(name);
                    return;
                }

                folder.Delete(recursive: true);
            });
        }
    }

    /// <summary>The files of a folder that is as it was written, or null.</summary>
    private static List<FileInfo>? Untouched(DirectoryInfo folder)
    {
        if (folder.Attributes.HasFlag(FileAttributes.ReparsePoint))
        {
            return null;
        }

        try
        {
            var files = new List<FileInfo>();
            foreach (var entry in folder.EnumerateFileSystemInfos("*", new EnumerationOptions { RecurseSubdirectories = true, AttributesToSkip = 0 }))
            {
                var name = Path.GetRelativePath(folder.FullName, entry.FullName).Replace('\\', '/');
                if (entry.Attributes.HasFlag(FileAttributes.ReparsePoint) || !(entry is FileInfo ? OwnFile().IsMatch(name) : name == "pictures"))
                {
                    return null;
                }

                if (entry is FileInfo file)
                {
                    files.Add(file);
                }
            }

            return files.Any(f => f.Name == "AGENTS.md") && files.Select(f => f.LastWriteTimeUtc).Distinct().Count() == 1 ? files : null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    private static void Quietly(Action clean)
    {
        try
        {
            clean();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Tried again when the next folder is made.
        }
    }

    /// <summary>
    /// The package as a part of a folder's name: only a name by Android's
    /// rule (no separators, no dots at an end), cut to a length, and not one
    /// Windows takes for a device ("con.example" is one with an extension).
    /// </summary>
    internal static string NamePart(string package)
    {
        if (package.Length == 0)
        {
            return "andruna";
        }

        if (!IsPackageName(package))
        {
            return "app";
        }

        var part = package.Length > MaxNamePart ? package[..MaxNamePart].TrimEnd('.') : package;
        return DeviceName().IsMatch(part) ? "app " + part : part;
    }

    /// <summary>The rule of <c>andruna_ipc::is_valid_package_name</c>.</summary>
    public static bool IsPackageName(string name) => name.Length <= 255 && PackageName().IsMatch(name);

    /// <summary>
    /// <paramref name="text"/> without what a person would not see and an
    /// agent might read: control and format characters (escape sequences,
    /// text direction, zero width, tags) and variation selectors. Line ends
    /// and tabs stay.
    /// </summary>
    public static string Clean(string text)
    {
        var b = new StringBuilder(text.Length);
        foreach (var r in text.ReplaceLineEndings("\n").EnumerateRunes())
        {
            if (r.Value is '\n' or '\t'
                || (Rune.GetUnicodeCategory(r) is not (UnicodeCategory.Control or UnicodeCategory.Format or UnicodeCategory.LineSeparator or UnicodeCategory.ParagraphSeparator)
                    && r.Value is not ((>= 0xFE00 and <= 0xFE0F) or (>= 0xE0000 and <= 0xE0FFF))))
            {
                b.Append(r);
            }
        }

        return b.ToString();
    }

    /// <summary>Redacted text without hidden characters; again redacted when they may have hidden something from it.</summary>
    private static string Evidence(string redacted, RedactionContext redaction)
    {
        var clean = Clean(redacted);
        return clean == redacted.ReplaceLineEndings("\n") ? clean : Redactor.Redact(clean, redaction);
    }

    private static string OneLine(string text) => Clean(text).Replace('\n', ' ').Replace('\t', ' ').Trim();

    private static string Facts(ReportPayload p, IReadOnlyList<MissingFunction>? missing, int pictures, DateTime made)
    {
        var app = p.Package.Length == 0 ? "none: the problem is about Andruna itself or no particular app"
            : IsPackageName(p.Package) ? p.Package
            : "not a valid package name, left out";
        var functions = p.Package.Length == 0 ? "none: no app"
            : missing is null ? "could not be read"
            : missing.Count == 0 ? "none recorded"
            : missing.Count.ToString(CultureInfo.InvariantCulture);
        return string.Create(CultureInfo.InvariantCulture, $"""
            # Facts

            - Andruna: {OneLine(p.AndrunaVersion)}
            - Windows: {OneLine(p.WindowsVersion)}
            - Processor: {OneLine(p.Architecture)}
            - App language: {OneLine(p.Language)}
            - App: {app}
            - Kind: {OneLine(p.Kind)} ({OneLine(p.Reason)})
            - Description: {(p.Description.Length > 0 ? "description.txt" : "none written")}
            - Crash: {(p.Crash.Length > 0 ? "crash.txt" : "none")}
            - Log: {(p.Log.Length > 0 ? "log.txt" : "none: empty, or the user left it out")}
            - Missing functions: {functions}
            - Pictures: {pictures}
            - Made: {made:yyyy-MM-dd HH:mm:ss} UTC
            """).ReplaceLineEndings("\n");
    }

    private static string MissingText(IReadOnlyList<MissingFunction>? missing, RedactionContext redaction)
    {
        if (missing is null or { Count: 0 })
        {
            return string.Empty;
        }

        var b = new StringBuilder("Calls, function\n");
        foreach (var m in missing.OrderByDescending(m => m.Calls).Take(MaxMissing))
        {
            b.Append(CultureInfo.InvariantCulture, $"{m.Calls}, {Redactor.Redact(OneLine(m.Name), redaction)}\n");
        }

        return missing.Count > MaxMissing
            ? b.Append(CultureInfo.InvariantCulture, $"... and {missing.Count - MaxMissing} more, called less often\n").ToString()
            : b.ToString();
    }

    [GeneratedRegex(@"\A[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)+\z")]
    private static partial Regex PackageName();

    [GeneratedRegex(@"\A(?:con|prn|aux|nul|com\d|lpt\d)(?:\.|\z)", RegexOptions.IgnoreCase | RegexOptions.CultureInvariant)]
    private static partial Regex DeviceName();

    [GeneratedRegex(@"\A" + UnfinishedPrefix + @"[0-9a-f]{32}\z")]
    private static partial Regex UnfinishedName();

    [GeneratedRegex(@"\A(?:app )?[A-Za-z0-9_.]+ \d{4}-\d\d-\d\d \d{6}(?: \(\d+\))?\z")]
    private static partial Regex FinishedName();

    [GeneratedRegex(@"\A(?:(?:facts|AGENTS|CLAUDE|diagnose)\.md|(?:description|crash|log|missing-functions)\.txt|pictures/\d+\.(?:png|jpg))\z")]
    private static partial Regex OwnFile();
}
