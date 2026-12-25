using Andruna.Manager.Core.Diagnostics;
using Xunit;

namespace Andruna.Manager.Tests;

public class IssueReportTests
{
    private static readonly RedactionContext Pc = new("dana", "DESKTOP-7Q2", [@"C:\Users\dana"]);

    [Fact]
    public void Redact_ReplacesProfilePathsInEveryForm()
    {
        var text = @"root=C:\Users\dana\AppData\Local\Andruna dir=c:/users/DANA/x json=C:\\Users\\dana\\y";
        var r = Redactor.Redact(text, Pc);
        Assert.Equal(@"root=%USERPROFILE%\AppData\Local\Andruna dir=%USERPROFILE%/x json=%USERPROFILE%\\y", r);
    }

    [Fact]
    public void Redact_ReplacesUserAndMachineNamesAsWholeWords()
    {
        var r = Redactor.Redact("user=dana host=DESKTOP-7Q2 Dana's file; danaher and adana stay", Pc);
        Assert.Equal("user=<user> host=<pc> <user>'s file; danaher and adana stay", r);
    }

    [Fact]
    public void Redact_ReplacesEmailsAndSids()
    {
        var r = Redactor.Redact(
            @"from someone.else+tag@mail.example.co.il mutex=Local\Andruna.sysd.S-1-5-21-1004336348-1177238915-682003330-1001.default",
            Pc);
        Assert.Equal(@"from <email> mutex=Local\Andruna.sysd.<sid>.default", r);
    }

    // Logs that an earlier version wrote are still there after an update.
    [Theory]
    [InlineData("line=\"@andruna media-session org.a.b 3 1500 1.0 61000 823 VGhlIFNvbmc= VGhlIEJhbmQ= -\" x=1",
        "line=\"@andruna media-session org.a.b <private>\" x=1")]
    [InlineData("line=\"@andruna media-art org.a.b iVBORw0KGgo=\"\nnext", "line=\"@andruna media-art org.a.b <private>\"\nnext")]
    [InlineData("line=\"@andruna shortcuts org.a.b 6368617432:44616e61:-\"", "line=\"@andruna shortcuts org.a.b <private>\"")]
    [InlineData("line=\"@andruna task-title org.a.b org.a.b 42 44616e61 -\"", "line=\"@andruna task-title org.a.b <private>\"")]
    [InlineData("event=media_controls_shown package=org.a.b status=\"Playing\" title=\"The \\\"Song\\\" title=2\"\nnext",
        "event=media_controls_shown package=org.a.b status=\"Playing\" title=<private>\nnext")]
    [InlineData("event=media_controls_shown package=org.a.b status=Playing title=\u05e9\u05d9\u05e8",
        "event=media_controls_shown package=org.a.b status=Playing title=<private>")]
    [InlineData("event=uri_handoff package=org.a.b scheme=https host=www.example.org handler=Browser",
        "event=uri_handoff package=org.a.b scheme=https host=<private> handler=Browser")]
    [InlineData("event=download_place_failed path=\"Pictures/My day.jpg\" error=\"denied\"",
        "event=download_place_failed path=<private> error=\"denied\"")]
    [InlineData("org.a.b/.Main task description: label=Letter to Dan primary color #ff", "org.a.b/.Main task description: label=<private> primary color #ff")]
    public void Redact_HidesContentInLogsOfEarlierVersions(string text, string want)
    {
        Assert.Equal(want, Redactor.Redact(text, Pc));
    }

    // What the log says today holds no content and stays.
    [Theory]
    [InlineData("line=\"@andruna media-session org.a.b state=3 title=12 artist=12 album=0 (sizes)\"")]
    [InlineData("line=\"@andruna media-art org.a.b art=12 (size)\"")]
    [InlineData("line=\"@andruna shortcuts org.a.b shortcuts=2 (count)\"")]
    [InlineData("line=\"@andruna task-title org.a.b org.a.b 42 label=8 icon=0 (sizes)\"")]
    [InlineData("line=\"@andruna media-session-end org.a.b\"")]
    [InlineData("event=media_controls_shown package=org.a.b status=Playing title_len=8 art_bytes=0")]
    [InlineData("event=uri_handoff package=org.a.b scheme=https handler=Browser")]
    public void Redact_KeepsTheLogLinesWithoutContent(string text)
    {
        Assert.Equal(text, Redactor.Redact(text, Pc));
    }

    // Every value is made up, joined from parts so that no scanner takes
    // it for a real one.
    [Theory]
    [InlineData("jwt eyJhbGciOiJub25l" + ".eyJzdWIiOiJ0ZXN0In0" + ".c2lnbmF0dXJl end", "jwt <secret> end")]
    [InlineData("got ya29" + ".a0TESTtestTEST_test-1234 ok", "got <secret> ok")]
    [InlineData("reg cTESTtest123:APA91b" + "TESTtestTEST-test_1234 ok", "reg <secret> ok")]
    [InlineData("Authorization: Bearer abcdefgh12345678ijkl", "Authorization: Bearer <secret>")]
    [InlineData("Authorization: AidLogin 1234567890123456:9876543210", "Authorization: AidLogin <secret>")]
    [InlineData("password=x1 next", "password=<secret> next")]
    [InlineData("password: \"two words\" next", "password: \"<secret>\" next")]
    [InlineData(@"line=""{\""access_token\"":\""abcd1234efgh\"",\""n\"":1}""", @"line=""{\""access_token\"":\""<secret>\"",\""n\"":1}""")]
    [InlineData("Set-Cookie: SID=abc; Path=/; Secure\nnext", "Set-Cookie: <secret>\nnext")]
    [InlineData("https://a.example/cb?code=4a5b6c7d&x=1", "https://a.example/cb?code=<secret>&x=1")]
    [InlineData("body QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVoxMjM0NTY3ODkw== end", "body <secret> end")]
    [InlineData("{\"userPassword\":\"hunter2\",\"n\":1}", "{\"userPassword\":\"<secret>\",\"n\":1}")]
    [InlineData("newPassword=abc loginToken=abcdefgh1", "newPassword=<secret> loginToken=<secret>")]
    [InlineData(@"{""password"":""ab\""cd99"",""n"":1}", @"{""password"":""<secret>"",""n"":1}")]
    [InlineData("password=ab&cd next", "password=<secret> next")]
    [InlineData("password=ab&user=x", "password=<secret>&user=x")]
    [InlineData("Authorization: Basic " + "dXNlcjpwYXNz", "Authorization: Basic <secret>")]
    [InlineData("Cookie: a=\"b\"; session=xyz12345\nnext", "Cookie: <secret>\nnext")]
    public void Redact_HidesWhatSignsIn(string text, string want)
    {
        Assert.Equal(want, Redactor.Redact(text, Pc));
    }

    [Theory]
    [InlineData("W/FirebaseInstanceId(1444): Token retrieval failed: SERVICE_NOT_AVAILABLE. Will retry token retrieval")]
    [InlineData("token=null access_token: null seq_token=12")]
    [InlineData("#0 0x7ff7 libfoo.so+0x1 build-id=0e0a26b61b06f0a1c5d6e7f80910a1b2c3d4e5f6 path=/data/app/libfoo.so")]
    [InlineData("host andruna-app.exe+0x6d81 pdb-id=441C0E6A2B3C4D5E8F90A1B2C3D4E5F61")]
    [InlineData("at x.y(r8-map-id-3177c6f2ac7b7d73ca6ac1155ff29c9e5ce3273318af12cdc56e7800082dc959:13)")]
    [InlineData("_ZN7android14AndroidRuntime8startRegEP7_JNIEnv12345678901234567890")]
    [InlineData("com.android.internal.policy.PhoneWindowManagerWithAVeryLongName2Handler")]
    [InlineData("basic authentication is not supported here")]
    public void Redact_KeepsWhatACrashIsReadBy(string text)
    {
        Assert.Equal(text, Redactor.Redact(text, Pc));
    }

    [Fact]
    public void Redact_LeavesShortNamesAndPlainTextAlone()
    {
        var pc = new RedactionContext("a", "x", []);
        const string text = "a crash in x86_64 code at 0x10";
        Assert.Equal(text, Redactor.Redact(text, pc));
    }

    [Fact]
    public void StarOnGitHub_OpensTheRepository()
    {
        var repo = new Uri(ProjectLinks.RepositoryUrl);
        Assert.Equal("https", repo.Scheme);
        Assert.Equal("github.com", repo.Host);
        Assert.Equal("/abaye123/andruna", repo.AbsolutePath);
    }
}
