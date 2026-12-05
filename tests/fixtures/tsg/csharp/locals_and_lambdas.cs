public class Totals
{
    public int Sum(int[] items)
    {
        int total = 0;
        foreach (var item in items)
//                           ^ defined: 3
        {
            total = total + item;
//           ^ defined: 5
//                   ^ defined: 5
//                          ^ defined: 6
        }
        return total;
//              ^ defined: 5
    }

    public int Apply(int seed)
    {
        var doubled = Twice(seed);
//                     ^ defined: 27
//                           ^ defined: 18
        return doubled;
//              ^ defined: 20
    }

    private int Twice(int n)
    {
        return n + n;
//             ^ defined: 27
    }
}
