using System.Text.Json;
using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

public sealed class MusicFolderStoreTests : MusicFiles
{
    private bool _private;

    private string StorePath => At("appdata/music-folders.json");

    private MusicFolderStore Open() => new(StorePath, () => _private);

    [Fact]
    public void Folders_survive_a_restart_in_the_order_they_were_added()
    {
        var store = Open();
        Assert.Empty(store.Folders);
        Assert.Equal(MusicFolderEdit.Done, store.Add(At("Zoo")));
        Assert.Equal(MusicFolderEdit.Done, store.Add(At("Абба")));

        Assert.Equal([At("Zoo"), At("Абба")], Open().Folders);
        using var json = JsonDocument.Parse(File.ReadAllText(StorePath));
        Assert.Equal(2, json.RootElement.GetProperty("folders").GetArrayLength());
        Assert.False(File.Exists(StorePath + ".tmp"));
    }

    [Fact]
    public void A_folder_is_listed_once_however_it_is_written()
    {
        var store = Open();
        store.Add(At("Music"));
        Assert.Equal(MusicFolderEdit.Unchanged, store.Add(At("Music") + Path.DirectorySeparatorChar));
        Assert.Equal(MusicFolderEdit.Unchanged, store.Add(Path.Combine(Root, "Other", "..", "Music")));
        if (OperatingSystem.IsWindows())
            Assert.Equal(MusicFolderEdit.Unchanged, store.Add(At("MUSIC")));
        Assert.Equal([At("Music")], store.Folders);
        Assert.Equal([At("Music")], Open().Folders);
    }

    [Fact]
    public void Duplicates_and_nonsense_in_the_file_are_left_out()
    {
        Write("appdata/music-folders.json", JsonSerializer.SerializeToUtf8Bytes(new
        {
            folders = new string?[] { At("A"), At("A") + Path.DirectorySeparatorChar, null, "", "relative", At("B") },
        }));
        Assert.Equal([At("A"), At("B")], Open().Folders);
    }

    [Fact]
    public void Removing_forgets_only_that_folder()
    {
        var store = Open();
        store.Add(At("A"));
        store.Add(At("B"));
        Assert.Equal(MusicFolderEdit.Done, store.Remove(At("A") + Path.DirectorySeparatorChar));
        Assert.Equal(MusicFolderEdit.Unchanged, store.Remove(At("A")));
        Assert.Equal([At("B")], Open().Folders);
    }

    [Theory]
    [InlineData("")]
    [InlineData("   ")]
    [InlineData("Music")]
    [InlineData("../Music")]
    public void Only_a_full_path_is_a_folder(string folder)
    {
        Assert.Equal(MusicFolderEdit.NotAFolder, Open().Add(folder));
        Assert.False(File.Exists(StorePath));
    }

    [Fact]
    public void A_private_session_uses_the_list_but_does_not_write()
    {
        Open().Add(At("A"));
        byte[] before = File.ReadAllBytes(StorePath);
        _private = true;
        var store = Open();
        Assert.True(store.ReadOnly);
        Assert.Equal([At("A")], store.Folders);
        Assert.Equal(MusicFolderEdit.Private, store.Add(At("B")));
        Assert.Equal(MusicFolderEdit.Private, store.Remove(At("A")));
        Assert.Equal([At("A")], store.Folders);
        Assert.Equal(before, File.ReadAllBytes(StorePath));
        Assert.Single(Directory.GetFiles(At("appdata")));

        _private = false; // the same store, once the session is over
        Assert.Equal(MusicFolderEdit.Done, store.Add(At("B")));
        Assert.Equal([At("A"), At("B")], Open().Folders);
    }

    [Fact]
    public void A_private_session_does_not_even_create_the_folder()
    {
        _private = true;
        Open().Add(At("A"));
        Assert.False(Directory.Exists(At("appdata")));
    }

    [Fact]
    public void A_broken_file_is_kept_beside_the_new_list_and_touched_only_by_a_change()
    {
        Write("appdata/music-folders.json", "{ \"folders\": [\"C:"u8.ToArray());
        _private = true;
        Assert.Empty(Open().Folders);
        Assert.Single(Directory.GetFiles(At("appdata")));

        _private = false;
        Assert.Equal(MusicFolderEdit.Done, Open().Add(At("A")));
        Assert.Equal([At("A")], Open().Folders);
        Assert.StartsWith("{ \"folders\": [\"C:", File.ReadAllText(Assert.Single(Directory.GetFiles(At("appdata"), "*.unreadable-*"))));
    }

    [Fact]
    public void A_file_that_breaks_twice_leaves_two_copies()
    {
        foreach (string broken in new[] { "{ \"folders\": [1", "{ \"folders\": [2" })
        {
            Write("appdata/music-folders.json", System.Text.Encoding.UTF8.GetBytes(broken));
            Assert.Equal(MusicFolderEdit.Done, Open().Add(At("A")));
        }
        Assert.Equal(["{ \"folders\": [1", "{ \"folders\": [2"],
            Directory.GetFiles(At("appdata"), "*.unreadable-*").Select(File.ReadAllText).Order());
    }

    [Fact]
    public void A_change_that_cannot_be_written_changes_nothing()
    {
        var store = Open();
        store.Add(At("A"));
        Directory.CreateDirectory(StorePath + ".tmp"); // the place it writes to first is taken
        Assert.Equal(MusicFolderEdit.NotSaved, store.Add(At("B")));
        Assert.Equal(MusicFolderEdit.NotSaved, store.Remove(At("A")));
        Assert.Equal([At("A")], store.Folders);
        Assert.Equal([At("A")], Open().Folders);
    }

    [Fact]
    public void A_list_that_is_locked_for_a_moment_is_not_replaced()
    {
        if (!OperatingSystem.IsWindows())
            return; // elsewhere a lock does not keep readers out
        Open().Add(At("A"));
        MusicFolderStore store;
        using (new FileStream(StorePath, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            store = Open();
            Assert.Empty(store.Folders);
            Assert.Equal(MusicFolderEdit.NotSaved, store.Add(At("B")));
        }
        Assert.Equal(MusicFolderEdit.Done, store.Add(At("B"))); // reads what is there first
        Assert.Equal([At("A"), At("B")], Open().Folders);
    }

    // ---- two running copies of the player ----

    [Fact]
    public void A_change_keeps_what_another_copy_saved_meanwhile()
    {
        Open().Add(At("Old"));
        MusicFolderStore first = Open(), second = Open();
        Assert.Equal(MusicFolderEdit.Done, first.Add(At("A")));
        Assert.Equal(MusicFolderEdit.Done, second.Add(At("B")));
        Assert.Equal([At("Old"), At("A"), At("B")], Open().Folders);
        Assert.Equal([At("Old"), At("A"), At("B")], second.Folders);

        Assert.Equal(MusicFolderEdit.Done, first.Remove(At("Old")));
        Assert.Equal([At("A"), At("B")], Open().Folders);
        Assert.Equal(MusicFolderEdit.Done, second.Add(At("C"))); // does not bring the removed one back
        Assert.Equal([At("A"), At("B"), At("C")], Open().Folders);
    }

    [Fact]
    public void A_change_the_other_copy_made_already_counts_as_done_here_once()
    {
        MusicFolderStore first = Open(), second = Open();
        first.Add(At("A"));
        Assert.Equal(MusicFolderEdit.Done, second.Add(At("A"))); // so that its songs are looked for here too
        Assert.Equal(MusicFolderEdit.Unchanged, second.Add(At("A")));

        first.Remove(At("A"));
        Assert.Equal(MusicFolderEdit.Done, second.Remove(At("A")));
        Assert.Equal(MusicFolderEdit.Unchanged, second.Remove(At("A")));
        Assert.Empty(second.Folders);
    }

    [Fact]
    public void A_file_that_broke_or_went_away_meanwhile_does_not_cost_the_folders_known_here()
    {
        var store = Open();
        store.Add(At("A"));
        File.WriteAllText(StorePath, "{ \"folders\": [");
        Assert.Equal(MusicFolderEdit.Done, store.Add(At("B")));
        Assert.Equal([At("A"), At("B")], Open().Folders);
        Assert.Equal("{ \"folders\": [", File.ReadAllText(Assert.Single(Directory.GetFiles(At("appdata"), "*.unreadable-*"))));

        File.Delete(StorePath);
        Assert.Equal(MusicFolderEdit.Done, store.Add(At("C")));
        Assert.Equal([At("A"), At("B"), At("C")], Open().Folders);
    }

    [Fact]
    public void A_list_that_is_locked_is_not_replaced_from_memory()
    {
        if (!OperatingSystem.IsWindows())
            return; // elsewhere a lock does not keep readers out
        var store = Open();
        store.Add(At("A"));
        using (new FileStream(StorePath, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            Assert.Equal(MusicFolderEdit.NotSaved, store.Add(At("B")));
            Assert.Equal(MusicFolderEdit.NotSaved, store.Remove(At("A")));
        }
        Assert.Equal([At("A")], store.Folders);
        Assert.Equal([At("A")], Open().Folders);
    }
}
