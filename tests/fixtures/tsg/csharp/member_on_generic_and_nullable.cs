public class Box<T>
{
    public void Open() { }
}

public class Plain
{
    public void Open() { }
}

public class App
{
    private Box<int> field;
    public Plain? Maybe { get; set; }

    public void Run(Box<string> arg, Plain? maybe)
    {
        arg.Open();
//          ^ defined: 3
        maybe.Open();
//            ^ defined: 8
        Box<int> local = new Box<int>();
        local.Open();
//            ^ defined: 3
        var made = new Box<long>();
        made.Open();
//           ^ defined: 3
        field.Open();
//            ^ defined: 3
        Maybe.Open();
//            ^ defined: 8
        Plain? nullable = null;
        nullable.Open();
//               ^ defined: 8
    }
}
