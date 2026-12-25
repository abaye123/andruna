using Andruna.Manager.Core.Reports;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Andruna.Manager.Pages;

/// <summary>
/// Shows what users and developers wrote (<see cref="SafeMarkdown"/>) with plain text
/// elements: a link only calls back, and a picture is loaded only after a
/// click. Each paragraph is laid out in the direction of its own text.
/// </summary>
internal static class MarkdownView
{
    private static readonly FontFamily Mono = new("Consolas");

    public static UIElement Card(IssuePostViewModel post, Func<Uri, Task> open)
    {
        var header = Ui.Paragraph(post.HeaderText, post.IsDeveloper ? "BodyStrongTextBlockStyle" : "CaptionTextBlockStyle");
        var top = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        top.Children.Add(header);
        if (post.IsNew)
        {
            top.Children.Add(new InfoBadge { VerticalAlignment = VerticalAlignment.Center });
            top.Children.Add(Ui.Paragraph(Loc.Get("ReportCenterMarkNews"), "CaptionTextBlockStyle"));
        }

        var panel = new StackPanel { Spacing = 8 };
        panel.Children.Add(top);
        Add(panel, post.Blocks, open);
        return new Border { Style = (Style)Application.Current.Resources["CardStyle"], Child = panel };
    }

    private static void Add(StackPanel panel, IReadOnlyList<MdBlock> blocks, Func<Uri, Task> open)
    {
        foreach (var block in blocks)
        {
            panel.Children.Add(Element(block, open));
        }
    }

    private static UIElement Element(MdBlock block, Func<Uri, Task> open)
    {
        switch (block.Kind)
        {
            case MdKind.Heading:
                return WithPictures(block.Text, open, "BodyStrongTextBlockStyle");
            case MdKind.Quote:
                return new Border
                {
                    // A style, so the bar follows the window's theme.
                    Style = (Style)Application.Current.Resources["QuoteStyle"],
                    Child = WithPictures(block.Text, open),
                };
            case MdKind.ListItem:
                var item = new Grid { ColumnSpacing = 8 };
                item.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
                item.ColumnDefinitions.Add(new ColumnDefinition());
                item.Children.Add(Ui.Paragraph(block.Marker));
                var text = (FrameworkElement)WithPictures(block.Text, open);
                Grid.SetColumn(text, 1);
                item.Children.Add(text);
                return item;
            case MdKind.Code:
                return Code(block.Plain);
            case MdKind.Table:
                return Table(block, open);
            case MdKind.Details:
                var inner = new StackPanel { Spacing = 8 };
                var expander = new Expander
                {
                    Header = block.Plain.Trim().Length > 0 ? SafeMarkdown.Line(block.Plain) : Loc.Get("ReportCenterDetails"),
                    HorizontalAlignment = HorizontalAlignment.Stretch,
                    HorizontalContentAlignment = HorizontalAlignment.Stretch,
                    Content = inner,
                };
                // A log may be long: made only when somebody wants to see it.
                expander.Expanding += (_, _) =>
                {
                    if (inner.Children.Count == 0)
                    {
                        Add(inner, block.Children, open);
                    }
                };
                return expander;
            default:
                return WithPictures(block.Text, open);
        }
    }

    private static UIElement Code(string text)
    {
        var block = Ui.Paragraph(text);
        block.FontFamily = Mono;
        block.FontSize = 12;
        block.TextWrapping = TextWrapping.NoWrap;
        block.IsTextSelectionEnabled = true;
        return new ScrollViewer
        {
            // Logs and code, whatever the language around them.
            FlowDirection = FlowDirection.LeftToRight,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Auto,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            HorizontalScrollMode = ScrollMode.Auto,
            MaxHeight = 320,
            Padding = new Thickness(0, 0, 0, 12),
            Content = block,
        };
    }

    private static UIElement Table(MdBlock block, Func<Uri, Task> open)
    {
        // The report's own tables have two or three columns; the rest is not worth more.
        const int maxColumns = 6;
        const int maxRows = 100;
        var grid = new Grid { ColumnSpacing = 16, RowSpacing = 4, FlowDirection = FlowDirection.LeftToRight };
        var columns = Math.Min(maxColumns, block.Rows.Count == 0 ? 0 : block.Rows.Max(r => r.Count));
        for (var c = 0; c < columns; c++)
        {
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = c == columns - 1 ? new GridLength(1, GridUnitType.Star) : GridLength.Auto });
        }

        for (var r = 0; r < Math.Min(maxRows, block.Rows.Count); r++)
        {
            grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            for (var c = 0; c < Math.Min(columns, block.Rows[r].Count); c++)
            {
                var cell = Text(block.Rows[r][c], open, null);
                Grid.SetRow(cell, r);
                Grid.SetColumn(cell, c);
                grid.Children.Add(cell);
            }
        }

        return grid;
    }

    /// <summary>The text, and under it a button for each picture in it.</summary>
    private static UIElement WithPictures(IReadOnlyList<MdInline> inlines, Func<Uri, Task> open, string? style = null)
    {
        var pictures = inlines.Where(i => i.IsPicture).ToList();
        if (pictures.Count == 0)
        {
            return Lines(inlines, open, style);
        }

        var panel = new StackPanel { Spacing = 8 };
        var rest = inlines.Where(i => !i.IsPicture).ToList();
        if (rest.Any(i => i.Text.Trim().Length > 0))
        {
            panel.Children.Add(Lines(rest, open, style));
        }

        foreach (var p in pictures)
        {
            panel.Children.Add(Picture(p));
        }

        return panel;
    }

    /// <summary>
    /// One text block for each line: Hebrew and English lines of one paragraph
    /// each need their own direction, and a text block has only one.
    /// </summary>
    private static UIElement Lines(IReadOnlyList<MdInline> inlines, Func<Uri, Task> open, string? style)
    {
        var lines = new List<List<MdInline>> { new() };
        foreach (var i in inlines)
        {
            var parts = i.Text.Split('\n');
            for (var p = 0; p < parts.Length; p++)
            {
                if (p > 0)
                {
                    lines.Add(new());
                }

                if (parts[p].Length > 0)
                {
                    lines[^1].Add(i with { Text = parts[p] });
                }
            }
        }

        // A very long paragraph stays one element.
        if (lines.Count is 1 or > 100)
        {
            return Text(inlines, open, style);
        }

        var panel = new StackPanel();
        foreach (var line in lines)
        {
            panel.Children.Add(Text(line, open, style));
        }

        return panel;
    }

    private static TextBlock Text(IReadOnlyList<MdInline> inlines, Func<Uri, Task> open, string? style)
    {
        var block = Ui.Paragraph(string.Empty, style);
        block.TextReadingOrder = TextReadingOrder.DetectFromContent;
        block.TextAlignment = TextAlignment.DetectFromContent;
        block.IsTextSelectionEnabled = true;
        foreach (var i in inlines)
        {
            var run = new Run { Text = i.Text };
            if (i.Bold)
            {
                run.FontWeight = FontWeights.SemiBold;
            }

            if (i.Italic)
            {
                run.FontStyle = global::Windows.UI.Text.FontStyle.Italic;
            }

            if (i.Code)
            {
                run.FontFamily = Mono;
            }

            if (i.Link is { } link)
            {
                // No NavigateUri: a click asks first.
                var hyperlink = new Hyperlink();
                hyperlink.Inlines.Add(run);
                ToolTipService.SetToolTip(hyperlink, SafeMarkdown.Shown(link));
                hyperlink.Click += async (_, _) => await open(link);
                block.Inlines.Add(hyperlink);
            }
            else
            {
                block.Inlines.Add(run);
            }
        }

        return block;
    }

    private static UIElement Picture(MdInline picture)
    {
        var link = picture.Link!;
        var place = new ContentControl();
        var button = new Button { Content = Loc.Format("ReportCenterPicture", link.IdnHost) };
        ToolTipService.SetToolTip(button, SafeMarkdown.Shown(link));
        button.Click += (_, _) =>
        {
            var bitmap = new BitmapImage { DecodePixelWidth = 900, DecodePixelType = DecodePixelType.Logical, AutoPlay = false };
            var image = new Image
            {
                Source = bitmap,
                MaxWidth = 900,
                MaxHeight = 600,
                Stretch = Stretch.Uniform,
                HorizontalAlignment = HorizontalAlignment.Left,
                FlowDirection = FlowDirection.LeftToRight,
            };
            image.ImageFailed += (_, _) => place.Content = Ui.Paragraph(Loc.Get("ReportCenterPictureFailed"));
            place.Content = image;
            bitmap.UriSource = link;
        };
        place.Content = button;
        return place;
    }
}
