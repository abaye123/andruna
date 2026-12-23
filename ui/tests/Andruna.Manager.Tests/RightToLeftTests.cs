using System.Runtime.CompilerServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Xml.Linq;
using Andruna.Manager.Core.Layout;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// Hebrew text is laid out right to left whatever its first word is, values
/// that are left to right by nature stay so inside it, and page titles never
/// break inside a word.
/// </summary>
public partial class RightToLeftTests
{
    private const char Lri = '\u2066';
    private const char Fsi = '\u2068';
    private const char Pdi = '\u2069';
    private const char Rlm = '\u200F';

    private static string Repo([CallerFilePath] string here = "") =>
        Path.GetFullPath(Path.Combine(Path.GetDirectoryName(here)!, "..", "..", ".."));

    private static string ManagerDir => Path.Combine(Repo(), "ui", "src", "Andruna.Manager");

    private static Dictionary<string, string> Strings(string language) =>
        XDocument.Load(Path.Combine(ManagerDir, "Strings", language, "Resources.resw"))
            .Root!.Elements("data")
            .ToDictionary(e => (string)e.Attribute("name")!, e => (string)e.Element("value")!);

    /// <summary>The text with every isolated run (and what it holds) taken out.</summary>
    private static string WithoutIsolates(string s)
    {
        var b = new StringBuilder();
        var depth = 0;
        foreach (var c in s)
        {
            if (c is Lri or Fsi)
            {
                depth++;
            }
            else if (c == Pdi)
            {
                Assert.True(depth > 0, $"an isolate is closed that was not opened: {s}");
                depth--;
            }
            else if (depth == 0)
            {
                b.Append(c);
            }
        }

        Assert.True(depth == 0, $"an isolate is not closed: {s}");
        return b.ToString();
    }

    [Fact]
    public void HebrewStrings_IsolateEveryLatinWord_AndPlaceholder()
    {
        // The report's file name becomes a file name; it is not laid out as a sentence.
        var exempt = new HashSet<string> { "DiagReportFileName" };
        var bad = Strings("he-IL")
            .Where(kv => !exempt.Contains(kv.Key) && HebrewLetter().IsMatch(kv.Value))
            .Where(kv => LatinOrPlaceholder().IsMatch(WithoutIsolates(kv.Value)))
            .Select(kv => kv.Key)
            .ToList();

        Assert.Equal(string.Empty, string.Join(", ", bad));
    }

    [Fact]
    public void HebrewStrings_ThatStartWithAnIsolate_StartRightToLeft()
    {
        // A paragraph whose first strong character is Latin (or an isolate) is
        // laid out left to right where the control does not force the
        // direction (a toast, a window title, a message box); a leading
        // right-to-left mark decides it.
        var bad = Strings("he-IL")
            .Where(kv => HebrewLetter().IsMatch(kv.Value))
            .Where(kv => kv.Value.TrimStart()[0] is Lri or Fsi || LatinLetter().IsMatch(kv.Value.TrimStart()[..1]))
            .Where(kv => kv.Key != "DiagReportFileName")
            .Select(kv => kv.Key)
            .ToList();

        Assert.Equal(string.Empty, string.Join(", ", bad));
    }

    [Fact]
    public void EnglishPlaceholders_AreIsolated()
    {
        // A Hebrew app label in an English sentence keeps its own direction.
        var bad = Strings("en-US")
            .Where(kv => Placeholder().IsMatch(WithoutIsolates(kv.Value)))
            .Select(kv => kv.Key)
            .ToList();

        Assert.Equal(string.Empty, string.Join(", ", bad));
    }

    [Fact]
    public void TextElements_TakeTheirDirectionFromTheUi()
    {
        var app = XDocument.Load(Path.Combine(ManagerDir, "App.xaml"));
        XNamespace x = "http://schemas.microsoft.com/winfx/2006/xaml";
        var styles = app.Descendants().Where(e => e.Name.LocalName == "Style").ToList();
        string? ReadingOrder(XElement style) => style.Elements()
            .Where(e => e.Name.LocalName == "Setter" && (string?)e.Attribute("Property") == "TextReadingOrder")
            .Select(e => (string?)e.Attribute("Value"))
            .FirstOrDefault();

        // Implicit styles for every text element, also inside control templates.
        foreach (var type in new[] { "TextBlock", "RichTextBlock", "TextBox" })
        {
            var implicitStyle = styles.SingleOrDefault(s => (string?)s.Attribute("TargetType") == type && s.Attribute(x + "Key") is null);
            Assert.True(implicitStyle is not null, type);
            Assert.Equal("UseFlowDirection", ReadingOrder(implicitStyle!));
        }

        // The named text styles the app uses replace the implicit one, so they carry the setter too.
        var used = Directory.EnumerateFiles(ManagerDir, "*.*", SearchOption.AllDirectories)
            .Where(f => (f.EndsWith(".xaml") || f.EndsWith(".cs")) && !f.Contains($"{Path.DirectorySeparatorChar}obj{Path.DirectorySeparatorChar}"))
            .SelectMany(f => TextStyle().Matches(File.ReadAllText(f)).Select(m => m.Groups[1].Value))
            .ToHashSet();
        Assert.NotEmpty(used);
        foreach (var name in used)
        {
            var style = styles.SingleOrDefault(s => (string?)s.Attribute(x + "Key") == name);
            Assert.True(style is not null, $"{name} has no TextReadingOrder style in App.xaml");
            Assert.Equal("UseFlowDirection", ReadingOrder(style!));
        }
    }

    [Theory]
    [InlineData("ReportPage.xaml.cs")]
    [InlineData("AppPage.xaml.cs")]
    public void DialogParagraphs_UseTheUiDirection(string file)
    {
        // "Send report" and the app page's
        // confirmations: every text block is a Ui.Paragraph (UseFlowDirection), and
        // every dialog is laid out in the UI's direction.
        var code = File.ReadAllText(Path.Combine(ManagerDir, "Pages", file));
        Assert.DoesNotContain("new TextBlock", code);
        var dialogs = Regex.Matches(code, @"new ContentDialog\s*\{(?<body>.*?)\n\s*\};", RegexOptions.Singleline);
        Assert.NotEmpty(dialogs);
        Assert.All(dialogs, d => Assert.Contains("FlowDirection = App.FlowDirection", d.Groups["body"].Value));
        Assert.All(Regex.Matches(code, @"new TextBox\s*\{(?<body>.*?)\n\s*\};", RegexOptions.Singleline), t =>
            Assert.Matches("FlowDirection = FlowDirection.LeftToRight|TextReadingOrder = TextReadingOrder.UseFlowDirection", t.Groups["body"].Value));
    }

    [Fact]
    public void InstallerHebrewTerms_AreRightToLeft_AndTheSameText()
    {
        var lang = Path.Combine(Repo(), "installer", "lang");
        var text = File.ReadAllText(Path.Combine(lang, "terms-he-IL.txt"))
            .Split('\n').Select(l => l.Trim()).Where(l => l.Length > 0).ToList();
        var rtf = File.ReadAllText(Path.Combine(lang, "terms-he-IL.rtf"));
        var paragraphs = RtfParagraph().Matches(rtf).Select(m => DecodeRtf(m.Groups["text"].Value)).ToList();

        Assert.Equal(text, paragraphs);
        Assert.All(RtfParagraph().Matches(rtf), m => Assert.Contains(@"\rtlpar\qr", m.Value));
        Assert.Contains(@"terms-he-IL.rtf""", File.ReadAllText(Path.Combine(Repo(), "installer", "andruna.nsi")));
    }

    [Fact]
    public void InstallerHebrewStrings_ThatStartWithALatinWord_StartRightToLeft()
    {
        var bad = File.ReadAllLines(Path.Combine(Repo(), "installer", "lang", "he-IL.nsh"))
            .Select(l => NsisString().Match(l))
            .Where(m => m.Success && LatinLetter().IsMatch(m.Groups["value"].Value[..1]))
            .Select(m => m.Groups["key"].Value)
            .ToList();

        Assert.Equal(string.Empty, string.Join(", ", bad));
    }

    private static string DecodeRtf(string s) =>
        RtfUnicode().Replace(s, m => ((char)(short)int.Parse(m.Groups[1].Value)).ToString())
            .Replace(@"\{", "{").Replace(@"\}", "}").Replace(@"\\", @"\");

    [Theory]
    [InlineData(1000)]
    [InlineData(640)]
    [InlineData(420)]
    [InlineData(260)]
    public void HeaderTitle_KeepsOneLine_AtANarrowWidth(double width)
    {
        // Diagnostics in English: the title and refresh, suggest, report, save, send.
        var title = (150.0, 40.0);
        var commands = new List<(double, double)> { (40, 32), (170, 32), (160, 32), (190, 32), (130, 32) };
        var (slots, height, oneLine) = HeaderLayout.Arrange(title, commands, width, 8, 12);

        // The title is never narrower than its natural width: it does not wrap.
        Assert.True(slots[0].Width >= 150, $"the title gets {slots[0].Width}");
        Assert.Equal(0, slots[0].Y, 3);
        Assert.All(slots, s => Assert.True(s.X >= 0 && s.X + s.Width <= width + 0.001, $"{s} is outside {width}"));
        Assert.Equal(oneLine, width >= 150 + 8 + 690 + 32);
        if (!oneLine)
        {
            // The commands are below the title and do not overlap each other.
            Assert.All(slots.Skip(1), s => Assert.True(s.Y >= 40 + 12 - 0.001));
            for (var i = 1; i < slots.Length; i++)
            {
                for (var j = i + 1; j < slots.Length; j++)
                {
                    var (a, b) = (slots[i], slots[j]);
                    Assert.False(a.X < b.X + b.Width && b.X < a.X + a.Width && a.Y < b.Y + b.Height && b.Y < a.Y + a.Height, $"{a} overlaps {b}");
                }
            }

            Assert.True(height >= slots.Skip(1).Max(s => s.Y + s.Height) - 0.001);
        }
        else
        {
            // One line: the commands end at the far edge.
            Assert.Equal(width, slots[^1].X + slots[^1].Width, 3);
        }
    }

    [Theory]
    [InlineData("0.1.0", "0.1.0-alpha.2", "0.1.0-alpha.2")]
    [InlineData("0.1.0-alpha.2", "0.1.0-alpha.2", "0.1.0-alpha.2")]
    [InlineData("0.1.0-alpha.1", "0.1.0-alpha.2", "0.1.0-alpha.1")]
    [InlineData("0.2.0", "0.1.0-alpha.2", "0.2.0")]
    [InlineData("0.1.0", "0.1.0", "0.1.0")]
    [InlineData("", "0.1.0-alpha.2", "")]
    public void ServiceVersion_IsTheFullProductVersionOfTheSameRelease(string reported, string product, string expected) =>
        Assert.Equal(expected, SettingsViewModel.ServiceVersion(reported, product));

    [Fact]
    public void Reports_CarryNoBidiControls()
    {
        var context = new Andruna.Manager.Core.Diagnostics.RedactionContext("someone", "PC", []);
        var text = "Service: ⁦Andruna⁩ ⁨0.1.0‑alpha.2⁩ ‏ok";
        Assert.Equal("Service: Andruna 0.1.0-alpha.2 ok", Andruna.Manager.Core.Diagnostics.Redactor.Redact(text, context));
    }

    [Fact]
    public void Versions_DoNotBreakAtTheirHyphen()
    {
        Assert.Equal("\u200E0.1.0\u2011alpha.2\u200E", SettingsViewModel.Unbroken("0.1.0-alpha.2"));
        Assert.Equal("\u200E0.1.0\u200E", SettingsViewModel.Unbroken("0.1.0"));
    }

    [GeneratedRegex("[\u05D0-\u05EA]")]
    private static partial Regex HebrewLetter();

    [GeneratedRegex("[A-Za-z]")]
    private static partial Regex LatinLetter();

    [GeneratedRegex(@"[A-Za-z]|\{\d+\}")]
    private static partial Regex LatinOrPlaceholder();

    [GeneratedRegex(@"\{\d+\}")]
    private static partial Regex Placeholder();

    [GeneratedRegex(@"\b([A-Za-z]+TextBlockStyle)\b")]
    private static partial Regex TextStyle();

    [GeneratedRegex(@"\\pard[^ ]* (?<text>.*?)\\par\b", RegexOptions.Singleline)]
    private static partial Regex RtfParagraph();

    [GeneratedRegex(@"\\u(-?\d+)\?")]
    private static partial Regex RtfUnicode();

    [GeneratedRegex(@"^LangString (?<key>\S+) \$\{LANG_HEBREW\} ""(?<value>.*)""$")]
    private static partial Regex NsisString();
}
