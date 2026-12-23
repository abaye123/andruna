using Microsoft.UI.Xaml;

namespace Andruna.Manager.Pages;

/// <summary>Sets UI Automation ids, for end-to-end checks.</summary>
internal static class AutomationHelpers
{
    public static void SetId(DependencyObject element, string id) =>
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetAutomationId(element, id);
}
