namespace OkPlayer.App;

/// <summary>Windows client-area layout in DIPs. Input is the available viewport, never a measured card.</summary>
internal readonly record struct PlayerLayout(
    double ContentWidth, double HeroWidth, double HeroHeight, double Gap, double SecondaryWidth,
    double SecondaryHeight, bool Compact, bool ShowAudio, bool ShowCapture, bool ShowSubtitles,
    bool ShowChapters, bool ShowSkip, bool ShowSpeed)
{
    public static PlayerLayout Measure(double width, double height, int recents)
    {
        bool compact = width < 640 || height < 420;
        double padding = compact ? 16 : width < 1008 ? 24 : 40;
        double maxWidth = Math.Clamp(width - 2 * padding, 0, 960);
        double gap = compact ? 8 : 16;
        // Header, open actions and status strip stay outside the poster. Leave room for the
        // draggable system title bar and use a vertical scroll fallback at large text sizes.
        double available = Math.Max(84, height - (compact ? 188 : 258));
        double hero = Math.Min(maxWidth * (recents == 1 ? 1 : compact ? .47 : .56),
            Math.Min(560, Math.Floor(available * 16 / 9)));
        double heroHeight = Math.Round(hero * 9 / 16);
        double content = recents == 1 ? hero : Math.Min(maxWidth, hero * 2.25 + gap);
        double rowHeight = Math.Max(0, (heroHeight - gap) / 2);
        double thumb = Math.Min(Math.Round(rowHeight * 16 / 9), Math.Max(0, (content - hero - gap) * .52));

        // Symmetric side columns keep Play centred. More carries every collapsed command.
        return new(content, hero, heroHeight, gap, thumb, rowHeight, compact, width >= 610,
            width >= 720, width >= 528, width >= 416, width >= 360, width >= 372);
    }

    public static (int Columns, double CardWidth) HistoryGrid(double viewport)
    {
        int columns = viewport < 640 ? 1 : viewport < 880 ? 3 : 4;
        // Reserve the scroll rail and two eight-DIP gutters per tile.
        return (columns, Math.Max(0, Math.Floor((Math.Min(viewport, 1008) - 64) / columns) - 16));
    }
}
