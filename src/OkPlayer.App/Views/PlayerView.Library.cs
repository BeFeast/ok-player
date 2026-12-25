using System;
using Microsoft.UI.Xaml;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Library;

namespace OkPlayer.App.Views;

/// <summary>The viewer's own folders with videos: their window, and playing what is picked there.</summary>
public sealed partial class PlayerView
{
    // Outlives its window, so opening it again does not start from nothing.
    private FolderLibrary? _library;
    private LibraryWindow? _libraryWindow;

    private void OnLibraryClick(object sender, RoutedEventArgs e)
    {
        if (_viewUnloaded)
            return;
        if (_libraryWindow is null)
        {
            _library ??= new FolderLibrary(
                () => new LocalCatalog(AppFolder(Environment.SpecialFolder.ApplicationData)), _history.Private); // next to history.json
            var library = _library;
            var window = new LibraryWindow(library);
            window.PlayRequested += PlayFromLibrary;
            window.Closed += (_, _) =>
            {
                library.Stop();
                _libraryWindow = null;
            };
            _libraryWindow = window;
        }
        _libraryWindow.Activate();
    }

    /// <summary>Open a video as from Explorer: the folder it is in becomes the queue. What plays now goes on until the
    /// file was found.</summary>
    private async void PlayFromLibrary(LibraryRow video)
    {
        if (_library is not { } library)
            return;
        _queueReturn.Choosing();
        int chosen = Choose(), switches = _queueResume.PrivateSwitches; // the latest choice wins
        VideoToOpen found = await library.FindAsync(video);
        if (_viewUnloaded || chosen != _opens.Choice)
            return; // something else was chosen meanwhile
        if (found.Path is not { } path)
        {
            string problem = found.Problem ?? "This video cannot be opened.";
            if (_libraryWindow is { } window)
                window.Notify(problem);
            else
                ShowToast(problem, TimeSpan.FromSeconds(7)); // it was closed meanwhile
            return;
        }
        _history.AlsoKnownAs([(path, video.ShownPath)]); // what was saved for the path through a link still counts
        _queueReturn.OpensAcross(switches);
        OpenMedia(path);
        if (_currentPath != path)
        {
            _libraryWindow?.Notify(NotOpenedNotice);
            return;
        }
        OpenedSince(switches);
        Vm.Play();
    }

    private void CloseLibrary()
    {
        _libraryWindow?.Close();
        _library?.Dispose();
    }
}
