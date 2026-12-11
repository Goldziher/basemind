public class Lid
{
    public void Lift() { }
}

public class Box
{
    public Lid Cover;
    public void Open() { }
}

public class Shelf
{
    private Box box;
    public Box Spare { get; set; }
    public Box Other, More;
    private int count;

    public void Run()
    {
        box.Open();
//          ^ defined: 9
        Spare.Open();
//            ^ defined: 9
        More.Open();
//           ^ defined: 9
        this.box.Open();
//               ^ defined: 9
        this.Spare.Open();
//                 ^ defined: 9
        box.Cover.Lift();
//                ^ defined: 3
        this.box.Cover.Lift();
//                     ^ defined: 3
        count.Open();
//            ^ defined:
        this.count.Open();
//                 ^ defined:
    }
}

public class Node
{
    public Node Next;
    public void Visit() { }

    public void Walk()
    {
        Next.Next.Next.Visit();
//                     ^ defined: 45
        this.Next.Next.Visit();
//                     ^ defined: 45
    }
}
