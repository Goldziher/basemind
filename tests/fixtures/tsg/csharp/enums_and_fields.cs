public enum Color
{
    Red,
    Green
}

public class Paint
{
    private const int Max = 3;
    public Color Current = Color.Green;
//          ^ defined: 1
//                          ^ defined: 1
//                                ^ defined: 4
    public int Limit = Max;
//                      ^ defined: 9
}
