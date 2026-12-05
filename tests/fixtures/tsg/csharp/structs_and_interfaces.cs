public interface IShape
{
    double Area();
}

public struct Point
{
    public double X;
    public double Y;

    public double Sum()
    {
        return X + Y;
//             ^ defined: 8
//                 ^ defined: 9
    }
}

public class Holder
{
    private Point origin;
//           ^ defined: 6
    private IShape shape;
//           ^ defined: 1
}
