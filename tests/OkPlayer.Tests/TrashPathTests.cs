using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>Which remembered paths name one certain file.</summary>
public sealed class TrashPathTests
{
    [Theory]
    [InlineData(@"C:\media\film.mkv")]
    [InlineData("d:/media/film.mkv")]
    [InlineData(@"C:\media\.hidden\a film. part 1.mkv")]
    [InlineData(@"C:\media\console.mkv")]
    [InlineData(@"C:\media\com10.mkv")]
    [InlineData(@"C:\media\..\film.mkv")]
    [InlineData(@"\\nas\films\film.mkv")]
    [InlineData(@"\\?\C:\media\film.mkv")]
    [InlineData(@"\\?\UNC\nas\films\film.mkv")]
    [InlineData(@"\\?\Volume{0b1f8d1e-0000-0000-0000-100000000000}\film.mkv")]
    public void AFullPath_IsFine(string path) => Assert.Null(TrashPath.ProblemOf(path));

    [Theory]
    [InlineData("film.mkv")]
    [InlineData(@"media\film.mkv")]
    [InlineData("C:film.mkv")]
    [InlineData(@"\film.mkv")]
    [InlineData("/film.mkv")]
    [InlineData("")]
    [InlineData(@"\\?\C:film.mkv")]
    public void APartOfAPath_IsRefused(string path) => Assert.Equal(TrashProblem.NotFullPath, TrashPath.ProblemOf(path));

    [Theory]
    [InlineData(@"C:\media\film.mkv.")]
    [InlineData(@"C:\media\film.mkv ")]
    [InlineData(@"C:\media.\film.mkv")]          // a folder is read differently as well
    [InlineData(@"\\?\C:\media\film.mkv.")]
    [InlineData(@"\\?\C:\media\..\film.mkv")]
    [InlineData(@"\\?\C:\media\\film.mkv")]
    [InlineData(@"\\?\C:\media/film.mkv")]
    [InlineData(@"\\.\C:\media\film.mkv")]
    [InlineData("//?/C:/media/film.mkv")]
    [InlineData(@"C:\media\nul.mkv")]
    [InlineData(@"C:\media\Com1.mkv")]
    [InlineData(@"C:\media\film.mkv:other")]
    public void ANameThatTheShellReadsDifferently_IsRefused(string path) =>
        Assert.Equal(TrashProblem.OddName, TrashPath.ProblemOf(path));

    [Fact]
    public void AnAddress_IsNotAFile() => Assert.Equal(TrashProblem.NotLocal, TrashPath.ProblemOf("https://example.org/film.mkv"));
}
