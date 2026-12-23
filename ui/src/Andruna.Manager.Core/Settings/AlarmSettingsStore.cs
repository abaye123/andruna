namespace Andruna.Manager.Core.Settings;

/// <summary>
/// Whether apps' alarms wake the PC (ADR 0234), which sysd reads
/// (crates/andruna-sysd/src/alarms.rs) in
/// <c>%LOCALAPPDATA%\Andruna\system\alarm-settings.txt</c>: UTF-8
/// <c>key=value</c> lines. <c>wake=yes</c> is on; anything else, or no file, is off.
/// </summary>
public sealed class AlarmSettingsStore(string systemDir)
{
    private const string Key = "wake";

    public string SettingsFile => Path.Combine(systemDir, "alarm-settings.txt");

    public bool LoadWake()
    {
        try
        {
            return KeyValueFile.IsYes(File.ReadAllText(SettingsFile), Key);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return false;
        }
    }

    public void SaveWake(bool on) => KeyValueFile.Save(SettingsFile, Key, on);
}
