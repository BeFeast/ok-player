using System.Reflection;
using System.Runtime.CompilerServices;
using OkPlayer.Render;
using OpenTK.Windowing.Desktop;

namespace OkPlayer.Tests.Render;

public sealed class HiddenGlWindowTests
{
    /// <summary>The garbage collector finalizes on a thread of its own, and an exception there ends the player.</summary>
    [Fact]
    public void AWindowThatCouldNotBeMade_IsCollectedWithoutAnException()
    {
        // What a constructor that throws leaves behind.
        object window = RuntimeHelpers.GetUninitializedObject(typeof(HiddenGlWindow));
        GC.SuppressFinalize(window); // the test does it instead, where an exception can be seen
        MethodInfo finalizer = typeof(NativeWindow).GetMethod("Finalize", BindingFlags.Instance | BindingFlags.NonPublic)!;

        Assert.Null(Record.Exception(() => finalizer.Invoke(window, null)));
    }
}
