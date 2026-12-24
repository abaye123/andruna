namespace Andruna.Manager.Core.Settings;

/// <summary>
/// Whether apps may use Vulkan (ADR 0265), which sysd reads at each start
/// of an app (crates/andruna-sysd/src/vulkan.rs) in
/// <c>%LOCALAPPDATA%\Andruna\system\graphics-settings.txt</c>: UTF-8
/// <c>key=value</c> lines. <c>vulkan=no</c> is off; anything else, or no file, is on.
/// </summary>
public sealed class GraphicsSettingsStore(string systemDir)
{
    private const string Key = "vulkan";

    public string SettingsFile => Path.Combine(systemDir, "graphics-settings.txt");

    public bool LoadVulkan()
    {
        try
        {
            return !KeyValueFile.IsNo(File.ReadAllText(SettingsFile), Key);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return true;
        }
    }

    public void SaveVulkan(bool on) => KeyValueFile.Save(SettingsFile, Key, on);
}
