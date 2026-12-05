namespace Outer
{
    namespace Inner
    {
        public class Gear { }
    }

    public class User
    {
        Inner.Gear g;
//       ^ defined: 3
//             ^ defined: 5
    }
}
