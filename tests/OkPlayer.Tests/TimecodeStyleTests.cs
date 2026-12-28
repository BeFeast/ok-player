using System.Xml.Linq;

namespace OkPlayer.Tests;

/// <summary>A running time must not shift as its digits change (#638). WinUI does not run in this project, so the
/// shipped dictionary is parsed and the style resolved the way XAML resolves it: BasedOn first, the last setter wins.</summary>
public class TimecodeStyleTests
{
    const string StyleKey = "OkTimecodeTextStyle";
    const string NumeralAlignment = "Typography.NumeralAlignment";

    static readonly XNamespace X = "http://schemas.microsoft.com/winfx/2006/xaml";
    static readonly string Root = Path.Combine(AppContext.BaseDirectory, "xaml");

    [Fact]
    public void TimecodeStyle_AsksForTabularFigures()
    {
        var typography = XDocument.Load(Path.Combine(Root, "OkPlayer.DesignSystem", "Themes", "Typography.xaml"));

        var setters = EffectiveSetters(typography, StyleKey);

        Assert.Equal("Tabular", setters.GetValueOrDefault(NumeralAlignment));
    }

    [Fact]
    public void NothingThatUsesTheTimecodeStyle_TakesTabularFiguresAway()
    {
        var files = Directory.GetFiles(Root, "*.xaml", SearchOption.AllDirectories);
        Assert.NotEmpty(files);

        var overrides = files.SelectMany(file => Overrides(XDocument.Load(file)).Select(found => $"{Path.GetFileName(file)}: {found}"));

        Assert.Empty(overrides);
    }

    [Theory]
    [InlineData("""<TextBlock Style="{StaticResource OkTimecodeTextStyle}" />""", 0)]
    [InlineData("""<TextBlock Style="{StaticResource OkTimecodeTextStyle}" Typography.NumeralAlignment="Tabular" />""", 0)]
    [InlineData("""<TextBlock Style="{StaticResource OkTimecodeTextStyle}" Typography.NumeralAlignment="Proportional" />""", 1)]
    [InlineData("""<Style BasedOn="{StaticResource OkTimecodeTextStyle}"><Setter Property="Typography.NumeralAlignment" Value="Normal" /></Style>""", 1)]
    [InlineData("""<TextBlock Typography.NumeralAlignment="Proportional" />""", 0)]
    public void AnOverrideIsFound(string markup, int expected) =>
        Assert.Equal(expected, Overrides(XDocument.Parse(markup)).Count());

    static Dictionary<string, string> EffectiveSetters(XDocument dictionary, string key)
    {
        var style = dictionary.Descendants().Single(e => e.Name.LocalName == "Style" && (string?)e.Attribute(X + "Key") == key);
        var setters = ResourceKey(style, "BasedOn") is { } parent ? EffectiveSetters(dictionary, parent) : [];
        foreach (var setter in Setters(style))
            setters[(string)setter.Attribute("Property")!] = (string)setter.Attribute("Value")!;
        return setters;
    }

    /// <summary>Elements with the style, and styles based on it, that set another alignment of digits.</summary>
    static IEnumerable<string> Overrides(XDocument markup) =>
        from element in markup.Descendants()
        where ResourceKey(element, "Style") == StyleKey || ResourceKey(element, "BasedOn") == StyleKey
        from value in Setters(element)
            .Where(setter => (string?)setter.Attribute("Property") == NumeralAlignment)
            .Select(setter => (string?)setter.Attribute("Value"))
            .Append((string?)element.Attribute(NumeralAlignment))
        where value is not null and not "Tabular"
        select $"{element.Name.LocalName} sets {value}";

    static IEnumerable<XElement> Setters(XElement style) => style.Elements().Where(e => e.Name.LocalName == "Setter");

    /// <summary>The key in <c>{StaticResource Key}</c>.</summary>
    static string? ResourceKey(XElement element, string attribute) =>
        ((string?)element.Attribute(attribute))?.Trim('{', '}').Split(' ', StringSplitOptions.RemoveEmptyEntries)[^1];
}
