public class Box
{
    public int Size;
    public void Open() { }
}

public class Crate : Box
{
    public void Seal() { }
}

public class App
{
    public void Run()
    {
        Box a = new Box();
        a.Open();
//        ^ defined: 4
        var b = new Box();
        b.Open();
//        ^ defined: 4
        Box c = new();
        c.Size = 1;
//        ^ defined: 3
        Crate d = new Crate();
        d.Open();
//        ^ defined: 4
        d.Seal();
//        ^ defined: 9
        var e = new Crate();
        e.Size = 2;
//        ^ defined: 3
        Box f = new Crate();
        f.Seal();
//        ^ defined:
        {
            Crate g = null;
            g.Seal();
//            ^ defined: 9
        }
    }
}
