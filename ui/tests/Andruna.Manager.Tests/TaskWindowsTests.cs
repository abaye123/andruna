using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// One window or several for an app (ADR 0270) on the app page: the line of
/// system\window-settings.txt sysd reads (crates/andruna-sysd/src/wm/settings.rs),
/// and the saved places of the app's further windows.
/// </summary>
public sealed class TaskWindowsTests : IDisposable
{
    private const string Notes = "com.example.notes";
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "andruna-tests-" + Guid.NewGuid().ToString("N"));

    private AndrunaPaths Paths => new(_dir);

    private TaskWindowsStore Store => new(Paths.System);

    public void Dispose()
    {
        if (Directory.Exists(_dir))
        {
            Directory.Delete(_dir, recursive: true);
        }
    }

    private AppPageViewModel AppPage(string package) =>
        new(package, new ServiceConnection(new SysdClient("andruna-tests-none-" + Guid.NewGuid().ToString("N")), new FakeHost(false)), new KeyStrings(), TestServices.AppPage(Paths));

    private string Text() => File.ReadAllText(Store.SettingsFile);

    [Fact]
    public void Several_ByDefault()
    {
        Assert.True(Store.Several(Notes));
        Assert.True(AppPage(Notes).SeveralWindows);
    }

    [Fact]
    public void Store_WritesWhatSysdReads_AndKeepsOtherLines()
    {
        const string others = "default=large\nwindows.com.example.notes2=one\n# a comment\nwindow_owner=app\n";
        Directory.CreateDirectory(Paths.System);
        File.WriteAllText(Store.SettingsFile, others);

        Store.Save(Notes, several: false);
        Assert.Equal(others + "windows.com.example.notes=one\n", Text());
        Assert.False(Store.Several(Notes));
        Store.Save(Notes, several: false);
        Assert.Equal(others + "windows.com.example.notes=one\n", Text());

        Store.Save(Notes, several: true);
        Assert.Equal(others, Text());
        Assert.True(Store.Several(Notes));
        Assert.False(Store.Several("com.example.notes2"));
        Assert.False(File.Exists(Store.SettingsFile + ".tmp"));
    }

    [Fact]
    public void Store_ReadsAsSysdDoes()
    {
        Directory.CreateDirectory(Paths.System);
        File.WriteAllText(Store.SettingsFile, "windows.com.example.notes=one\nwindows.com.example.notes=two\n");
        Assert.False(Store.Several(Notes));
        File.WriteAllText(Store.SettingsFile, "windows.com.example.notes=one\r\nwindows.com.example.notes = several\r\n");
        Assert.True(Store.Several(Notes));
    }

    [Fact]
    public void OtherWindowSettingsKeepTheChoice()
    {
        Store.Save(Notes, several: false);
        new WindowSizeStore(Paths.System).SetApp(Notes, WindowSizePreset.Large);
        new JoystickStore(Paths.System).Save(Notes, new JoystickChoice(true, false, 30));
        Assert.False(Store.Several(Notes));
    }

    [Fact]
    public void AppPage_TurnsItOffAndOn()
    {
        var vm = AppPage(Notes);
        var changed = new List<string?>();
        vm.PropertyChanged += (_, e) => changed.Add(e.PropertyName);

        vm.SeveralWindows = false;
        Assert.Contains(nameof(AppPageViewModel.SeveralWindows), changed);
        Assert.Equal("windows.com.example.notes=one\n", Text());
        Assert.False(AppPage(Notes).SeveralWindows);
        vm.SeveralWindows = true;
        Assert.Equal(string.Empty, Text());
    }

    [Fact]
    public void AppPage_SaysWhenTheChoiceIsNotSaved()
    {
        Store.Save(Notes, several: false);
        var vm = AppPage(Notes);
        using (File.Open(Store.SettingsFile, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            vm.SeveralWindows = false;
        }

        Assert.NotNull(vm.Notice);
        Assert.Equal("windows.com.example.notes=one\n", Text());
    }

    [Fact]
    public void ResettingTheSavedSize_CoversEveryWindowOfTheApp()
    {
        var sizes = new WindowSizeStore(Paths.System);
        var dir = Path.GetDirectoryName(sizes.SavedFile(Notes))!;
        Directory.CreateDirectory(dir);
        string[] own = [Notes + ".txt", Notes + "@2.txt", Notes + "@3.txt"];
        string[] others = ["com.example.notes2.txt", "com.example.notes2@2.txt"];
        foreach (var f in own.Concat(others))
        {
            File.WriteAllText(Path.Combine(dir, f), "left=1\n");
        }

        Assert.True(sizes.HasSaved(Notes));
        File.Delete(Path.Combine(dir, own[0]));
        Assert.True(sizes.HasSaved(Notes));
        sizes.ResetSaved(Notes);
        Assert.False(sizes.HasSaved(Notes));
        Assert.Equal(others.Order(), Directory.GetFiles(dir).Select(f => Path.GetFileName(f)!).Order());
        sizes.ResetSaved(Notes);
    }
}
