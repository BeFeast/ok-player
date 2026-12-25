using System;
using System.Collections.Generic;
using OkPlayer.Core;
using Xunit;

namespace OkPlayer.Tests;

public class MenuTurnsTests
{
    private readonly MenuTurns _turns = new();
    private readonly List<string> _items = [], _ran = [];

    /// <summary>As the menu does it: fill it and show it, unless one before has yet to say that it closed.</summary>
    private void Show(string entry)
    {
        if (!_turns.Begin(() => Show(entry), () => _ran.Add(entry)))
            return;
        _items.Clear();
        _items.Add(entry);
        _turns.Shown();
    }

    private void Closed() => _turns.Closed(_items.Clear);

    [Fact]
    public void AMenuAskedForWhileTheOneBeforeCloses_KeepsItsItemsAndItsAction()
    {
        Show("first");
        Show("second"); // the first is hidden, and its Closed event has not come
        Assert.Equal(["first"], _items);
        Assert.Empty(_ran);

        Closed();
        Assert.Equal(["second"], _items);
        Assert.Equal(["first"], _ran);
        Assert.False(_turns.Waiting);

        Closed();
        Assert.Empty(_items);
        Assert.Equal(["first", "second"], _ran);
    }

    [Fact]
    public void OfSeveralThatWait_OnlyTheLatestOpens()
    {
        Show("first");
        Show("second");
        Show("third");
        Assert.True(_turns.Waiting);
        Closed();
        Assert.Equal(["third"], _items);
        Closed();
        Assert.Equal(["first", "third"], _ran);
    }

    [Fact]
    public void AMenuThatNeverCameUp_DoesNotKeepTheNextOneAway()
    {
        Assert.True(_turns.Begin(() => _ran.Add("again"), () => _ran.Add("first")));
        Show("second"); // the first was not shown, so no Closed event is to come
        Assert.Equal(["second"], _items);
        Closed();
        Assert.Equal(["second"], _ran);
    }

    [Fact]
    public void AMenuThatIsGone_OpensAgainAtOnce()
    {
        Show("first");
        Closed();
        Show("second");
        Assert.Equal(["second"], _items);
    }

    [Fact]
    public void WhatRunsAfterAMenu_MayOpenItAgain()
    {
        Assert.True(_turns.Begin(() => { }, () => Show("from the action")));
        _turns.Shown();
        Closed();
        Assert.Equal(["from the action"], _items);
    }
}
