public class Box<T>
{
    private T value;
//          ^ defined: 1
    public T Get() { return value; }
//         ^ defined: 1
//                           ^ defined: 3
}

public class Holder
{
    private Box<Holder> box;
//           ^ defined: 1
//               ^ defined: 10
}
