using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// The arrow keys as a touch joystick (ADR 0228) on the app page: the lines
/// of system\window-settings.txt sysd reads (crates/andruna-sysd/src/wm/settings.rs),
/// the other lines kept, and "Reset stick position".
/// </summary>
public sealed class JoystickTests : IDisposable
{
    private const string Game = "com.example.game";
    private static readonly KeyStrings Strings = new();
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "andruna-tests-" + Guid.NewGuid().ToString("N"));

    private AndrunaPaths Paths => new(_dir);

    private JoystickStore Store => new(Paths.System);

    public void Dispose()
    {
        if (Directory.Exists(_dir))
        {
            Directory.Delete(_dir, recursive: true);
        }
    }

    private AppPageViewModel AppPage(string package) =>
        new(package, new ServiceConnection(new SysdClient("andruna-tests-none-" + Guid.NewGuid().ToString("N")), new FakeHost(false)), Strings, TestServices.AppPage(Paths));

    private string Text() => File.ReadAllText(Store.SettingsFile);

    [Fact]
    public void OffByDefault()
    {
        Assert.Equal(JoystickChoice.Off, Store.Load(Game));
        var vm = AppPage(Game);
        Assert.False(vm.JoystickOn);
        Assert.False(vm.HasJoystickAnchor);
        Assert.Equal(JoystickChoice.DefaultRadius, vm.JoystickRadius);
    }

    [Fact]
    public void Store_WritesWhatSysdReads_AndKeepsOtherLines()
    {
        Directory.CreateDirectory(Paths.System);
        File.WriteAllText(Store.SettingsFile, "default=large\njoystick.org.other=arrows\nwindow_owner=app\n");

        Store.Save(Game, new JoystickChoice(true, true, 20));
        Assert.Equal("default=large\njoystick.org.other=arrows\nwindow_owner=app\n"
                     + "joystick.com.example.game=arrows_wasd\njoystick_radius.com.example.game=20\n", Text());
        Assert.Equal(new JoystickChoice(true, true, 20), Store.Load(Game));
        Assert.Equal(new JoystickChoice(true, false, JoystickChoice.DefaultRadius), Store.Load("org.other"));

        // A change replaces the app's lines in place; the default radius is not written.
        Store.Save(Game, new JoystickChoice(true, false, JoystickChoice.DefaultRadius));
        Assert.Equal("default=large\njoystick.org.other=arrows\nwindow_owner=app\njoystick.com.example.game=arrows\n", Text());

        // Off removes them.
        Store.Save(Game, JoystickChoice.Off);
        Assert.Equal("default=large\njoystick.org.other=arrows\nwindow_owner=app\n", Text());
        Assert.False(File.Exists(Store.SettingsFile + ".tmp"));
    }

    [Fact]
    public void Store_IgnoresValuesSysdIgnores()
    {
        Directory.CreateDirectory(Paths.System);
        File.WriteAllText(Store.SettingsFile, "joystick.com.example.game=keys\njoystick_radius.com.example.game=90\n");
        Assert.Equal(JoystickChoice.Off, Store.Load(Game));
    }

    [Fact]
    public void WindowSizeChangesKeepTheJoystick()
    {
        Store.Save(Game, new JoystickChoice(true, false, 30));
        new WindowSizeStore(Paths.System).SetApp(Game, WindowSizePreset.Large);
        Assert.Equal(new JoystickChoice(true, false, 30), Store.Load(Game));
    }

    [Fact]
    public void AppPage_TurnsItOnAndOff()
    {
        var vm = AppPage(Game);
        var changed = new List<string?>();
        vm.PropertyChanged += (_, e) => changed.Add(e.PropertyName);

        vm.JoystickOn = true;
        Assert.Contains(nameof(AppPageViewModel.JoystickOn), changed);
        Assert.Equal("joystick.com.example.game=arrows\n", Text());
        vm.JoystickWasd = true;
        vm.JoystickRadius = 25.4;
        Assert.Equal(new JoystickChoice(true, true, 25), Store.Load(Game));
        vm.JoystickRadius = 99;
        Assert.Equal(JoystickChoice.MaxRadius, vm.JoystickRadius);

        vm.JoystickOn = false;
        Assert.Equal(string.Empty, Text());
        Assert.False(AppPage(Game).JoystickOn);
    }

    [Fact]
    public void AppPage_ResetsTheStickPosition()
    {
        Store.Save(Game, new JoystickChoice(true, false, JoystickChoice.DefaultRadius));
        Directory.CreateDirectory(Path.GetDirectoryName(Store.AnchorFile(Game))!);
        File.WriteAllText(Store.AnchorFile(Game), "x=0.5\ny=0.5\n");
        var before = File.GetLastWriteTimeUtc(Store.SettingsFile);
        File.SetLastWriteTimeUtc(Store.SettingsFile, before.AddMinutes(-5));

        var vm = AppPage(Game);
        Assert.True(vm.HasJoystickAnchor);
        Assert.Equal(Strings.Get("AppJoystickAnchorSet"), vm.JoystickAnchorText);
        vm.ResetJoystickAnchor();
        Assert.False(vm.HasJoystickAnchor);
        Assert.False(File.Exists(Store.AnchorFile(Game)));
        Assert.Equal(Strings.Get("AppJoystickAnchorDefault"), vm.JoystickAnchorText);
        // Written again, so sysd applies the default center to an open window.
        Assert.True(File.GetLastWriteTimeUtc(Store.SettingsFile) > before.AddMinutes(-5));
        Assert.True(vm.JoystickOn);
    }
}
