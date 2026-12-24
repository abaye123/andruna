using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;

namespace Andruna.Manager.Pages;

/// <summary>Small conversions for x:Bind function bindings.</summary>
public static class Ui
{
    public static Visibility Visible(bool value) => value ? Visibility.Visible : Visibility.Collapsed;

    public static Visibility Hide(bool value) => value ? Visibility.Collapsed : Visibility.Visible;

    public static Visibility Empty(string? value) => string.IsNullOrEmpty(value) ? Visibility.Visible : Visibility.Collapsed;

    public static Visibility NotEmpty(string? value) => string.IsNullOrEmpty(value) ? Visibility.Collapsed : Visibility.Visible;

    public static bool HasText(string? value) => !string.IsNullOrEmpty(value);

    /// <summary>
    /// A wrapping paragraph of UI text, laid out in the UI language's direction
    /// whatever its first word is ("Andruna ..." stays right to left in Hebrew).
    /// </summary>
    public static TextBlock Paragraph(string text, string? style = null)
    {
        var block = new TextBlock
        {
            Text = text,
            TextWrapping = TextWrapping.Wrap,
            TextReadingOrder = TextReadingOrder.UseFlowDirection,
        };
        if (style is not null)
        {
            block.Style = (Style)Application.Current.Resources[style];
        }

        return block;
    }

    /// <summary>An image from a file sysd wrote (an app icon), or null when there is none.</summary>
    public static ImageSource? Image(string? path) =>
        !string.IsNullOrEmpty(path) && File.Exists(path) ? new BitmapImage(new Uri(path)) : null;
}
