using System.ComponentModel;
using Microsoft.UI.Xaml;
using OkPlayer.Core.Library;

namespace OkPlayer.App.ViewModels;

/// <summary>A chosen folder in the list of the Library window.</summary>
public sealed class LibraryFolderRow(LibraryFolder folder) : INotifyPropertyChanged
{
    private LibraryFolder _folder = folder;

    public LibraryFolder Folder
    {
        get => _folder;
        set
        {
            if (_folder == value)
                return;
            _folder = value;
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(null));
        }
    }

    public string Path => _folder.Path;
    public string Title => _folder.Name;
    public string Caption => LibraryText.Caption(_folder);
    public string RemoveName => $"Remove {_folder.Name} from the library";

    public event PropertyChangedEventHandler? PropertyChanged;

    public override string ToString() => $"{Title}, {Caption}"; // what a screen reader says
}

/// <summary>A subfolder, a video, or a place that did not open.</summary>
public sealed class LibraryEntryRow(LibraryRow row) : INotifyPropertyChanged
{
    private LibraryRow _row = row;

    public LibraryRow Row
    {
        get => _row;
        set
        {
            if (_row == value)
                return;
            _row = value;
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(null));
        }
    }

    public string Name => _row.Name;
    public string Detail => _row.Detail;
    public string Hint => _row.ShownPath;
    public string Glyph => _row.Kind switch
    {
        LibraryRowKind.Folder => "\uE8B7",
        LibraryRowKind.Video => "\uE714",
        _ => "\uE7BA",
    };
    public Visibility DetailVisibility => _row.Detail.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    public double NameOpacity => _row.Available ? 1.0 : 0.55;

    public event PropertyChangedEventHandler? PropertyChanged;

    public override string ToString()
    {
        string kind = _row.Kind == LibraryRowKind.Folder ? "folder" : _row.Kind == LibraryRowKind.Video ? "video" : "not opened";
        return Detail.Length > 0 ? $"{Name}, {kind}, {Detail}" : $"{Name}, {kind}";
    }
}
