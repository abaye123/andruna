using System.Runtime.CompilerServices;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text.RegularExpressions;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Tests;

/// <summary>The parts of the updater on their own (ADR 0193).</summary>
public sealed class UpdateTests(StandInInstallers installers) : IClassFixture<StandInInstallers>, IDisposable
{
    private readonly string _work = Directory.CreateTempSubdirectory("andruna-update-").FullName;

    public void Dispose() => Directory.Delete(_work, recursive: true);

    private static UpdateRelease Release(string version, bool prerelease = false, string sha = "00") =>
        new(version, prerelease, string.Empty, new UpdateAsset(1, "x", "x", 1, sha));

    private static SemVersion V(string text) => SemVersion.Parse(text)!;

    [Fact]
    public void Versions_AreOrderedByPrecedence()
    {
        string[] order = ["0.1.0-alpha", "0.1.0-alpha.1", "0.1.0-alpha.3", "0.1.0-alpha.10", "0.1.0-alpha.beta", "0.1.0-beta.2", "0.1.0-beta.11", "0.1.0-rc.1", "0.1.0", "0.1.1-alpha.1", "0.1.1", "0.2.0", "0.10.0", "1.0.0"];
        for (var i = 0; i < order.Length; i++)
        {
            for (var j = 0; j < order.Length; j++)
            {
                Assert.Equal(i.CompareTo(j), Math.Sign(V(order[i]).CompareTo(V(order[j]))));
            }
        }

        Assert.Equal(V("v0.1.0+build.5"), V("0.1.0"));
    }

    [Theory]
    [InlineData("")]
    [InlineData("1.0")]
    [InlineData("01.0.0")]
    [InlineData("1.0.0-alpha.01")]
    [InlineData("1.0.0-")]
    [InlineData("nightly")]
    [InlineData("1.0.0\n")]
    public void WhatIsNoVersion_IsNotRead(string text) => Assert.Null(SemVersion.Parse(text));

    [Fact]
    public void Choice_TakesTheNewest_NeverAnOlderOne_AndKeepsStableUsersOnStable()
    {
        UpdateRelease[] all = [Release("0.1.0-alpha.3", true), Release("0.1.0-alpha.10", true, "10"), Release("0.1.0-alpha.9", true), Release("0.0.9")];
        string? Choose(string current, params string[] refused) => ReleaseList.Choose(all, V(current), refused)?.Version;

        Assert.Equal("0.1.0-alpha.10", Choose("0.1.0-alpha.3"));
        Assert.Equal("0.1.0-alpha.9", Choose("0.1.0-alpha.3", "10"));
        Assert.Null(Choose("0.1.0-alpha.10"));
        Assert.Null(Choose("0.1.0-alpha.11"));
        Assert.Null(Choose("0.0.9"));
        Assert.Equal("0.0.9", Choose("0.0.8"));

        // Marked as a pre-release on GitHub, whatever its number says.
        Assert.Null(ReleaseList.Choose([Release("0.2.0", prerelease: true)], V("0.1.0"), []));
        Assert.Equal("0.1.0", ReleaseList.Choose([Release("0.1.0"), Release("0.1.0-rc.1", true)], V("0.1.0-alpha.3"), [])?.Version);
    }

    private static string Json(string tag, string name, string url, string digest, string size = "410801656", string draft = "false") =>
        $$"""[{"tag_name":"{{tag}}","draft":{{draft}},"prerelease":true,"body":"x","assets":[{"id":7,"name":"{{name}}","size":{{size}},"digest":{{digest}},"browser_download_url":"{{url}}"}]}]""";

    [Fact]
    public void TheReleaseList_IsReadAsGitHubWritesIt()
    {
        const string Digest = "\"sha256:cb0a569836deb8984c573962284b2b7e0c21ed0dde44c6798a484a7df7a24a15\"";
        const string Name = "Andruna-0.1.0-alpha.3-setup-arm64-x64.exe";
        const string Downloads = "https://github.com/abaye123/andruna/releases/download/";
        IReadOnlyList<UpdateRelease>? Parse(string json, string architecture = "x64") => ReleaseList.Parse(json, architecture, Downloads);

        var ok = Json("v0.1.0-alpha.3", Name, Downloads + "v0.1.0-alpha.3/" + Name, Digest);
        Assert.Equal(new UpdateAsset(7, Name, Downloads + "v0.1.0-alpha.3/" + Name, 410801656, "cb0a569836deb8984c573962284b2b7e0c21ed0dde44c6798a484a7df7a24a15"), Assert.Single(Parse(ok)!).Asset);
        Assert.Single(Parse(ok, "arm64")!);
        Assert.Empty(Parse(ok, "x86")!);

        Assert.Empty(Parse(Json("v0.1.0-alpha.3", Name, Downloads + "v0.1.0-alpha.3/" + Name, Digest, draft: "true"))!);
        Assert.Empty(Parse(Json("v0.1.0-alpha.4", Name, Downloads + "v0.1.0-alpha.3/" + Name, Digest))!);
        Assert.Empty(Parse(Json("v0.1.0-alpha.3", Name, "https://example.org/" + Name, Digest))!);
        Assert.Empty(Parse(Json("v0.1.0-alpha.3", Name, Downloads + "v0.1.0-alpha.3/" + Name, "null"))!);
        Assert.Empty(Parse(Json("v0.1.0-alpha.3", Name, Downloads + "v0.1.0-alpha.3/" + Name, Digest, "\"5\""))!);
        Assert.Empty(Parse(Json("nightly", Name, Downloads + Name, Digest))!);
        Assert.Null(Parse("<html>"));
        Assert.Null(Parse("""{"message":"rate limit"}"""));
    }

    [Fact]
    public void Notes_ArePlainTextOfALimitedLength()
    {
        const string Notes = "# Andruna 9\n\n**Download:** x\n\n## What's new\n\n- **Send a report** without\n  an account ([ADR 1](https://github.com/x)).\n- `code` <https://example.org>\n\n\n\n### Fixed\n\nTwo\nlines.‮\u0007 <!-- hidden -->";
        Assert.Equal("- Send a report without an account (ADR 1).\n- code\n\nFixed\n\nTwo lines.", string.Join('\n', ReleaseNotes.ToPlainText(Notes).Split('\n').Select(l => l.TrimEnd())));
        var cut = ReleaseNotes.ToPlainText(string.Concat(Enumerable.Repeat("- a line of notes\n", 5000)));
        Assert.InRange(cut.Length, ReleaseNotes.MaxLength / 2, ReleaseNotes.MaxLength + 4);
        Assert.EndsWith("\n...", cut, StringComparison.Ordinal);
        Assert.Equal(string.Empty, ReleaseNotes.ToPlainText(null));
    }

    [Fact]
    public void FailedChecks_BackOffUpToADay()
    {
        var now = DateTimeOffset.UnixEpoch;
        double Minutes(int failures, TimeSpan? after = null) => (UpdateSchedule.AfterFailure(now, failures, after, 0) - now).TotalMinutes;
        Assert.Equal([15, 30, 60, 120], Enumerable.Range(1, 4).Select(n => Minutes(n)));
        Assert.Equal(24 * 60, Minutes(50));
        Assert.Equal(90, Minutes(1, TimeSpan.FromMinutes(90)));
        Assert.Equal(24 * 60, Minutes(1, TimeSpan.FromDays(400)));
        Assert.InRange(UpdateSchedule.AfterSuccess(now, 0) - now, TimeSpan.FromHours(21), TimeSpan.FromHours(22));
        Assert.InRange(UpdateSchedule.AfterSuccess(now, 1) - now, TimeSpan.FromHours(26), TimeSpan.FromHours(27));
    }

    [Fact]
    public void AClockThatWasWrong_DoesNotStopTheChecks()
    {
        var now = DateTimeOffset.UnixEpoch.AddYears(56);
        Assert.True(UpdateSchedule.IsCheckDue(new UpdateState { LastCheck = now.AddYears(5), NextCheck = now.AddYears(5) }, now, false));
        Assert.True(UpdateSchedule.IsAskDue(new UpdateState { Asked = new AskedVersion("1.0.0", now.AddYears(5)) }, "1.0.0", now));
    }

    [Fact]
    public void QuietMeansWithoutABreak()
    {
        var gate = new QuietGate(TimeSpan.FromSeconds(20));
        var t = DateTimeOffset.UnixEpoch;
        Assert.False(gate.Observe(false, t));
        Assert.False(gate.Observe(true, t.AddSeconds(15)));
        Assert.False(gate.Observe(false, t.AddSeconds(16)));
        Assert.False(gate.Observe(false, t.AddSeconds(35)));
        Assert.True(gate.Observe(false, t.AddSeconds(36)));
    }

    private async Task<(UpdateFailure Failure, string? Detail)> Verify(byte[] file, byte[]? published = null, string version = "0.1.0-alpha.4", UpdateSource? source = null)
    {
        published ??= file;
        var path = Path.Combine(_work, "setup.exe");
        File.WriteAllBytes(path, file);
        var release = new UpdateRelease(version, true, string.Empty, new UpdateAsset(1, "x", "x", published.Length, Convert.ToHexStringLower(SHA256.HashData(published))));
        using var result = await InstallerVerifier.OpenAsync(path, release, source ?? new UpdateSource(new Uri("https://example.org"), "x", [installers.Signer]));
        Assert.Equal(result.Failure == UpdateFailure.None, result.Held is not null);
        if (result.Held is not null)
        {
            // Nobody can change or replace it until it runs.
            Assert.Throws<IOException>(() => File.WriteAllBytes(path, []));
            Assert.Throws<IOException>(() => File.Delete(path));
            Assert.Throws<IOException>(() => File.Move(path, path + ".old"));
        }

        return (result.Failure, result.Detail);
    }

    [Fact]
    public async Task OnlyOurUnchangedInstallerOfTheOfferedVersion_IsAccepted()
    {
        Assert.Equal((UpdateFailure.None, null), await Verify(installers.Next));

        // Other bytes than the published ones.
        Assert.Equal(UpdateFailure.Corrupt, (await Verify(installers.Next[..^100], installers.Next)).Failure);
        Assert.Equal(UpdateFailure.Corrupt, (await Verify(installers.Tampered, installers.Next)).Failure);

        // The digest fits, since whoever replaces the file replaces it too: the signature decides.
        Assert.Equal((UpdateFailure.Untrusted, "signature status 0x80096010"), await Verify(installers.Tampered));
        Assert.Equal((UpdateFailure.Untrusted, "signature status 0x800B0100"), await Verify(installers.Unsigned));
        Assert.Equal(UpdateFailure.Untrusted, (await Verify(installers.Next[..^100])).Failure);
        Assert.StartsWith("signed by", (await Verify(installers.OtherSigner)).Detail, StringComparison.Ordinal);
        Assert.StartsWith("signed by", (await Verify(installers.Next, source: UpdateSource.Product)).Detail, StringComparison.Ordinal);

        // Rightly signed, but not what was offered.
        Assert.Equal(UpdateFailure.Untrusted, (await Verify(installers.Old)).Failure);
        Assert.Equal(UpdateFailure.Untrusted, (await Verify(installers.OtherProduct)).Failure);
        Assert.Equal((UpdateFailure.None, null), await Verify(installers.Old, version: "0.1.0-alpha.2"));
    }

    /// <summary>
    /// The product's own pins against a real release, when ANDRUNA_REAL_INSTALLER
    /// names one (Andruna-&lt;version&gt;-setup-arm64-x64.exe); without it this does nothing.
    /// </summary>
    [Fact]
    public async Task APublishedInstaller_IsAcceptedByTheProductsPins()
    {
        if (Environment.GetEnvironmentVariable("ANDRUNA_REAL_INSTALLER") is not { Length: > 0 } path)
        {
            return;
        }

        var version = Regex.Match(Path.GetFileName(path), "^Andruna-(.+)-setup-").Groups[1].Value;
        string digest;
        await using (var file = File.OpenRead(path))
        {
            digest = Convert.ToHexStringLower(await SHA256.HashDataAsync(file));
        }

        var release = new UpdateRelease(version, true, string.Empty, new UpdateAsset(1, "x", "x", new FileInfo(path).Length, digest));
        using var result = await InstallerVerifier.OpenAsync(path, release, UpdateSource.Product);
        Assert.Equal((UpdateFailure.None, null), (result.Failure, result.Detail));
    }

    [Fact]
    public void TheFolder_IsClosedToApps_AndKeepsWhatItNeeds()
    {
        var folder = new UpdateFolder(Path.Combine(_work, "updates"));
        using (folder.TryOpen())
        {
            var rules = new DirectoryInfo(folder.Path).GetAccessControl();
            Assert.True(rules.AreAccessRulesProtected);
            var allowed = rules.GetAccessRules(true, true, typeof(SecurityIdentifier)).Cast<FileSystemAccessRule>().Select(r => r.IdentityReference.Value).ToHashSet();
            using var me = WindowsIdentity.GetCurrent();
            Assert.Equal(new HashSet<string> { me.User!.Value, "S-1-5-18", "S-1-5-32-544" }, allowed);
            Assert.Null(folder.TryOpen());
        }

        var release = Release("9.0.0", sha: new string('a', 64));
        var state = new UpdateState
        {
            Download = new UpdateDownload(release, true) { ETag = "\"x\"", Paused = true },
            Asked = new AskedVersion("9.0.0", DateTimeOffset.UnixEpoch),
            Failure = UpdateFailure.NoSpace,
        };
        folder.Save(state);
        var loaded = folder.Load();
        Assert.Equal((state.Download, state.Asked, state.Failure), (loaded.Download, loaded.Asked, loaded.Failure));

        File.WriteAllText(folder.PartialPath(release.Asset), "x");
        File.WriteAllText(Path.Combine(folder.Path, "old-setup.exe"), "x");
        folder.CleanUp(loaded);
        Assert.Equal([Path.GetFileName(folder.PartialPath(release.Asset)), "lock", "state.json"], Directory.GetFiles(folder.Path).Select(Path.GetFileName).Order());

        File.WriteAllText(Path.Combine(folder.Path, "state.json"), "{ broken");
        Assert.Null(folder.Load().Download);
    }

    [Fact]
    public void Settings_AreOnUnlessTurnedOff()
    {
        var store = new SettingsStore(Path.Combine(_work, "manager.json"));
        Assert.True(store.Load() is { AutoCheckUpdates: true, AutoInstallUpdates: true });
        File.WriteAllText(store.Path, """{ "language": "hebrew" }""");
        Assert.True(store.Load() is { AutoCheckUpdates: true, AutoInstallUpdates: true });
        store.Update(s => s with { AutoCheckUpdates = false });
        Assert.True(store.Load() is { AutoCheckUpdates: false, AutoInstallUpdates: true });
        Assert.Contains("\"auto_check_updates\": false", File.ReadAllText(store.Path), StringComparison.Ordinal);
    }

    [Theory]
    [InlineData("android", true)]
    [InlineData("com.google.android.gms", true)]
    [InlineData("com.android.vending", true)]
    [InlineData("com.example.music", false)]
    [InlineData(null, false)]
    public void OnlyProcessesThatRunWithoutAnyApp_AreLeftOut(string? package, bool expected) => Assert.Equal(expected, InstalledWork.IsSystemPackage(package));

    [Fact]
    public void RunningWork_SeesProgramsOfTheFolder_AndNothingElse()
    {
        // A copy of a Windows program stands in for an app's process without a window.
        var system = Environment.GetFolderPath(Environment.SpecialFolder.System);
        var app = Path.Combine(_work, "andruna-app.exe");
        var service = Path.Combine(_work, "andruna-sysd.exe");
        File.Copy(Path.Combine(system, "PING.EXE"), app);
        File.Copy(app, service);
        var work = new InstalledWork(_work);
        Assert.Equal((0, 0, false), (work.Look().Windows.Count, work.Look().Background, work.Look().ManagerOpen));

        System.Diagnostics.Process Run(string exe) => System.Diagnostics.Process.Start(
            new System.Diagnostics.ProcessStartInfo(exe, "-n 60 127.0.0.1") { CreateNoWindow = true, RedirectStandardOutput = true })!;
        using var waiting = Run(service);
        using var working = Run(app);
        try
        {
            Assert.Equal((0, 1), (work.Look().Windows.Count, work.Look().Background));
            Assert.False(new InstalledWork(Path.Combine(_work, "other")).Look().Any);
            working.PriorityClass = System.Diagnostics.ProcessPriorityClass.Idle;
            Assert.False(work.Look().Any, "an app that is only kept to open fast");
            working.PriorityClass = System.Diagnostics.ProcessPriorityClass.Normal;
            Assert.Equal(1, work.Look().Background);
            working.Kill();
            working.WaitForExit();
            Assert.False(work.Look().Any);
        }
        finally
        {
            waiting.Kill();
            waiting.WaitForExit();
        }
    }

    [Fact]
    public void AShippedBuild_HasNoOtherSourceOrSigner()
    {
        static string Repo([CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(Path.GetDirectoryName(here)!, "..", "..", ".."));
        var src = Path.Combine(Repo(), "ui", "src");
        var files = Directory.EnumerateFiles(src, "*.cs", SearchOption.AllDirectories).Where(f => !f.Contains(@"\obj\", StringComparison.Ordinal)).ToDictionary(f => f, File.ReadAllText);

        // Another source can only come from DebugOverrides, in code that only Debug builds have.
        Assert.Equal(["DebugOverrides.cs"], files.Where(f => f.Value.Contains("ANDRUNA_UPDATE_", StringComparison.Ordinal)).Select(f => Path.GetFileName(f.Key)));
        Assert.Equal(["DebugOverrides.cs", "UpdateSource.cs"], files.Where(f => Regex.IsMatch(f.Value, @"new (Core\.Updates\.)?(UpdateSource|PinnedSigner)\(|UpdateSource \w+ \{ get; \} = new\(")).Select(f => Path.GetFileName(f.Key)).Order());
        var overrides = files.Single(f => Path.GetFileName(f.Key) == "DebugOverrides.cs").Value.ReplaceLineEndings("\n");
        var debugOnly = Regex.Match(overrides, @"\n#if DEBUG\n(?<debug>.*?)\n#else\n(?<shipped>.*?)\n#endif\n", RegexOptions.Singleline);
        Assert.Contains("ANDRUNA_UPDATE_", debugOnly.Groups["debug"].Value, StringComparison.Ordinal);
        Assert.DoesNotContain("ANDRUNA_UPDATE_", overrides.Replace(debugOnly.Groups["debug"].Value, string.Empty, StringComparison.Ordinal), StringComparison.Ordinal);
        Assert.Contains("UpdateSource => Core.Updates.UpdateSource.Product;", debugOnly.Groups["shipped"].Value, StringComparison.Ordinal);

        // The same for the list of extra components (ADR 0286).
        Assert.Equal(["ComponentSource.cs", "DebugOverrides.cs"], files.Where(f => Regex.IsMatch(f.Value, @"new (Core\.Components\.)?ComponentSource\(|ComponentSource \w+ \{ get; \} = new\(")).Select(f => Path.GetFileName(f.Key)).Order());
        Assert.DoesNotContain("ANDRUNA_COMPONENTS_", overrides.Replace(debugOnly.Groups["debug"].Value, string.Empty, StringComparison.Ordinal), StringComparison.Ordinal);
        Assert.Contains("ComponentSource => Core.Components.ComponentSource.Product;", debugOnly.Groups["shipped"].Value, StringComparison.Ordinal);

        var product = UpdateSource.Product;
        Assert.Equal("https://api.github.com/repos/abaye123/andruna/releases", product.Releases.GetLeftPart(UriPartial.Path));
        Assert.Equal("EBAE118B2C6434273890DE749EC457C34FE1A882", Assert.Single(product.Signers).Thumbprint);
    }
}
