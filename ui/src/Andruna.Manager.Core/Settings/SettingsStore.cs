using System.Text.Json;
using System.Text.Json.Serialization;
using Andruna.Manager.Core.Localization;

namespace Andruna.Manager.Core.Settings;

/// <summary>The theme choice in settings.</summary>
public enum AppTheme
{
    System,
    Light,
    Dark,
}

/// <summary>How the library shows the installed apps.</summary>
public enum LibraryView
{
    /// <summary>Tiles in a grid (the default).</summary>
    Grid,

    /// <summary>One row per app.</summary>
    List,
}

/// <summary>Preferences of the management app itself.</summary>
public sealed record ManagerSettings
{
    public AppLanguage Language { get; init; } = AppLanguage.System;

    public AppTheme Theme { get; init; } = AppTheme.System;

    public LibraryView LibraryView { get; init; } = LibraryView.Grid;

    /// <summary>Look for a newer version of Andruna by itself (ADR 0193). Downloading one is always asked about.</summary>
    public bool AutoCheckUpdates { get; init; } = true;

    /// <summary>A downloaded update the user chose to install "when Andruna closes" is installed then.</summary>
    public bool AutoInstallUpdates { get; init; } = true;

    /// <summary>Look now and then, while Andruna is open, whether a followed report changed (ADR 0266).</summary>
    public bool CheckFollowedReports { get; init; } = true;
}

/// <summary>
/// Reads and writes <see cref="ManagerSettings"/> as JSON. A missing or
/// unreadable file gives the defaults; writes replace the file atomically.
/// </summary>
public sealed class SettingsStore(string path)
{
    private static readonly JsonSerializerOptions Options = new()
    {
        WriteIndented = true,
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        Converters = { new JsonStringEnumConverter(JsonNamingPolicy.SnakeCaseLower, allowIntegerValues: false) },
    };

    /// <summary>%LOCALAPPDATA%\Andruna\system\manager.json (see 02-architecture.md, "Data on disk").</summary>
    public static string DefaultPath => System.IO.Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        "Andruna",
        "system",
        "manager.json");

    public string Path { get; } = path;

    public ManagerSettings Load()
    {
        try
        {
            using var stream = File.OpenRead(Path);
            return JsonSerializer.Deserialize<ManagerSettings>(stream, Options) ?? new ManagerSettings();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return new ManagerSettings();
        }
    }

    /// <summary>
    /// Reads the file, changes it with <paramref name="change"/> and writes it
    /// back, so a page that changes one setting keeps what other pages saved.
    /// </summary>
    public ManagerSettings Update(Func<ManagerSettings, ManagerSettings> change)
    {
        var next = change(Load());
        Save(next);
        return next;
    }

    public void Save(ManagerSettings settings)
    {
        Directory.CreateDirectory(System.IO.Path.GetDirectoryName(Path)!);
        var temp = Path + ".tmp";
        File.WriteAllBytes(temp, JsonSerializer.SerializeToUtf8Bytes(settings, Options));
        File.Move(temp, Path, overwrite: true);
    }
}
