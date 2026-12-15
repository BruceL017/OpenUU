using System.Windows;
using System.Windows.Controls;
using OpenUU.App;
using OpenUU.Shared;

namespace OpenUU.Views;

public partial class MainWindow
{
    private bool _refreshingTail;

    private void RefreshTailscale()
    {
        var tail = _state.Tailscale;
        _refreshingTail = true;
        try {
            bool plugin = tail.Mode == TailMode.Plugin;
            bool enabled = tail.Mode != TailMode.Off;
            static Visibility Show(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;
            TailChoice.SelectedIndex = (int)tail.Mode;
            TailChoice.IsEnabled = TailActions.IsEnabled = !tail.Busy;
            TailOnly.IsChecked = tail.Only;
            TailOnly.IsEnabled = enabled && !tail.Busy;
            string status = tail.Busy ? "busy" : tail.Mode == TailMode.SystemClient && tail.State == "login"
                ? "system_login" : tail.State;
            TailState.Text = L10n.T("tail." + status) + (tail.Local == null ? "" : " · " + tail.Local);
            TailService.Visibility = Show(plugin && _state.IsServiceModeActive);
            TailInstall.Visibility = TailFile.Visibility = Show(plugin && tail.Available &&
                (!tail.Installed || tail.State is "verify" or "unavailable"));
            TailRemove.Visibility = Show(plugin && tail.Installed);
            TailLogin.Visibility = Show(plugin && tail.State is "login" or "browser");
            TailLogout.Visibility = Show(plugin && tail.State is "ready" or "approval");
            TailRetry.Visibility = Show(enabled && tail.State is "login" or "unavailable" or "starting" or "no_cli");
            TailPeers.Visibility = Show(tail.Peers.Length > 0);
            if (TailNodes.ItemsSource is not TailPeer[] old || !old.SequenceEqual(tail.Peers)) {
                var selected = TailNodes.SelectedItem as TailPeer;
                TailNodes.ItemsSource = tail.Peers;
                TailNodes.SelectedItem = tail.Peers.FirstOrDefault(p => p.Id == selected?.Id) ?? tail.Peers.FirstOrDefault();
            }
        }
        finally { _refreshingTail = false; }
    }

    private void TailChoiceChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_refreshingTail && !_syncingUi && TailChoice.SelectedIndex >= 0)
            _state.Tailscale.Select((TailMode)TailChoice.SelectedIndex, TailOnly.IsChecked == true);
    }

    private void TailOnlyClicked(object sender, RoutedEventArgs e) =>
        _state.Tailscale.SetOnly(TailOnly.IsChecked == true);

    private async void TailAction(object sender, RoutedEventArgs e)
    {
        var tail = _state.Tailscale;
        try {
            if (sender == TailLogin) tail.Login();
            if (sender == TailRetry) tail.Select(tail.Mode, tail.Only);
            if (sender == TailLogout) await tail.LogoutAsync();
            if (sender == TailInstall) await tail.InstallAsync(null);
            if (sender == TailFile) {
                var picker = new Microsoft.Win32.OpenFileDialog { Filter = "OpenUU Tailscale (*.exe)|*.exe" };
                if (picker.ShowDialog(this) == true) await tail.InstallAsync(picker.FileName);
            }
            if (sender == TailRemove) tail.Uninstall();
        }
        catch (OperationCanceledException) { }
        catch (Exception) {
            System.Windows.MessageBox.Show(this, L10n.T("tail.failed"), "Tailscale", MessageBoxButton.OK, MessageBoxImage.Warning);
        }
    }

    private void UseTailPeer(object sender, RoutedEventArgs e)
    {
        if (TailNodes.SelectedItem is not TailPeer peer) return;
        _state.QuickConnectPassword = "";
        _state.QuickConnectTarget = peer.Ip;
        _state.SelectedTab = SidebarTab.RemoteHome;
    }
}
