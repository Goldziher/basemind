namespace Shapes
{
    public class Box
    {
        public void Open() { }
    }

    public class Maker
    {
        public Box Make() { return null; }
    }
}

public class App
{
    public void Run(Shapes.Maker maker)
    {
        var inferred = Make();
        inferred.Open();
//               ^ defined:
        var called = maker.Make();
        called.Open();
//             ^ defined:
        Missing absent = null;
        absent.Open();
//             ^ defined:
        stranger.Open();
//               ^ defined:
        var boxes = new Shapes.Box[1];
        boxes.Open();
//            ^ defined:
        Shapes.Box qualified = null;
        qualified.Open();
//                ^ defined:
        var copy = inferred;
        copy.Open();
//           ^ defined:
        Box wrong = null;
        wrong.Open();
//            ^ defined:
    }

    private Shapes.Box Make() { return null; }
}
