public class Calculator
{
    public int Add(int a, int b)
    {
        return Twice(a) + b;
//              ^ defined: 11
//                   ^ defined: 3
//                        ^ defined: 3
    }

    private int Twice(int x)
    {
        return x * 2;
//             ^ defined: 11
    }

    public int Run()
    {
        return Add(1, 2);
//              ^ defined: 3
    }

    public int Chain()
    {
        return this.Twice(Run());
//                   ^ defined: 11
//                         ^ defined: 17
    }
}
