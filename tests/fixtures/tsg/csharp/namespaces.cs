namespace Outer
{
    public class Widget { }
}

class Consumer
{
    Outer.Widget w;
//   ^ defined: 1
//         ^ defined: 3
}
