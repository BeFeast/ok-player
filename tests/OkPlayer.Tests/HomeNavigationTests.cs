using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>Home and History beside loaded media, and the way back to it.</summary>
public class HomeNavigationTests
{
    private readonly HomeNavigation _nav = new();
    private bool _media, _loading;

    private PlayerPage Page => _nav.Page(_media, _loading);
    private bool CanReturn => _nav.CanReturn(_media, _loading);

    private void Open(bool keepPage = false)
    {
        (_media, _loading) = (false, true);
        _nav.Opening(keepPage);
    }

    private void Load()
    {
        (_media, _loading) = (true, false);
        _nav.Loaded();
    }

    private void End()
    {
        (_media, _loading) = (false, false);
        _nav.Closed();
    }

    private void Play() { Open(); Load(); }

    [Fact]
    public void Idle_ShowsHomeOrHistory_WithNothingToReturnTo()
    {
        Assert.Equal((PlayerPage.Home, false), (Page, CanReturn));
        _nav.ShowHistory(active: false);
        Assert.Equal((PlayerPage.History, false), (Page, CanReturn));
        _nav.CloseHistory();
        Assert.Equal((PlayerPage.Home, false), (Page, CanReturn));
    }

    [Fact]
    public void Opening_ShowsTheSpinner_ThenTheVideo_WithoutAWayBack()
    {
        _nav.ShowHistory(active: false);
        Open();
        Assert.Equal((PlayerPage.Loading, false), (Page, CanReturn));
        Load();
        Assert.Equal((PlayerPage.Video, false), (Page, CanReturn));
        End();
        Assert.Equal(PlayerPage.Home, Page); // not the History the video was opened from
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void AwayFromTheVideo_OffersTheWayBack_OnBothPages(bool history)
    {
        Play();
        if (history) _nav.ShowHistory(active: true); else _nav.ShowHome(active: true);
        Assert.Equal((history ? PlayerPage.History : PlayerPage.Home, true), (Page, CanReturn));
        _nav.ReturnToVideo();
        Assert.Equal((PlayerPage.Video, false), (Page, CanReturn));
    }

    [Fact]
    public void BackFromHistory_LeadsHome_AndKeepsTheWayBack()
    {
        Play();
        _nav.ShowHistory(active: true);
        _nav.CloseHistory();
        Assert.Equal((PlayerPage.Home, true), (Page, CanReturn));
    }

    [Fact]
    public void HomeFromHistory_LeavesHistory()
    {
        _nav.ShowHistory(active: false);
        _nav.ShowHome(active: false);
        Assert.Equal(PlayerPage.Home, Page);
    }

    [Fact]
    public void LateLoadedNotice_DoesNotPullTheUserOffHistory()
    {
        Play();
        _nav.ShowHistory(active: true);
        _nav.Loaded(); // the view reports loaded media at every refresh
        Assert.Equal((PlayerPage.History, true), (Page, CanReturn));
    }

    [Fact]
    public void ChoosingAnotherItem_TakesTheWindow()
    {
        Play();
        _nav.ShowHome(active: true);
        Open();
        Assert.Equal((PlayerPage.Loading, false), (Page, CanReturn));
        Load();
        Assert.Equal(PlayerPage.Video, Page);
    }

    [Fact]
    public void NextPlaylistItem_LeavesTheUserOnHome()
    {
        Play();
        _nav.ShowHome(active: true);
        Open(keepPage: true);
        Assert.Equal((PlayerPage.Home, true), (Page, CanReturn));
        Load();
        Assert.Equal((PlayerPage.Home, true), (Page, CanReturn));
    }

    [Fact]
    public void NextPlaylistItem_StaysOnTheVideo_ForSomeoneWatching()
    {
        Play();
        Open(keepPage: true);
        Assert.Equal(PlayerPage.Loading, Page);
        Load();
        Assert.Equal(PlayerPage.Video, Page);
    }

    [Theory]
    [InlineData(48)]           // one bar
    [InlineData(48 + 8 + 48)]  // two
    [InlineData(235)]          // one with a long reason in large text
    [InlineData(60 + 8 + 235)]
    public void TheBarsThatLeadBack_HaveRoomBelowThePage(double height) =>
        Assert.InRange(HomeNavigation.InsetFor(height), height + 8, height + 24); // they float a little above the footer

    [Theory]
    [InlineData(48)]
    [InlineData(250)]
    [InlineData(320)]
    public void ThePanelWithUpNext_EndsAboveTheBars(double height) =>
        Assert.InRange(HomeNavigation.PanelInsetFor(height), 50 + height, 50 + height + 16); // they begin 50 above the edge

    [Fact]
    public void WithoutABar_ThePanelEndsAboveTheControlBar() => Assert.Equal(80, HomeNavigation.PanelInsetFor(0));

    [Fact]
    public void WithoutABar_ThePageGoesDownToTheFooter() => Assert.Equal(0, HomeNavigation.InsetFor(0));

    [Fact]
    public void ClosedOrFailedMedia_TakesTheWayBackAlong()
    {
        Play();
        _nav.ShowHome(active: true);
        End();
        Assert.Equal((PlayerPage.Home, false), (Page, CanReturn));
        Open(keepPage: true); // a later playlist hop is not "away" from anything
        Assert.Equal(PlayerPage.Loading, Page);
    }
}
