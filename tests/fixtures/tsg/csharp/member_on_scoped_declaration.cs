using System;
using System.Collections.Generic;

public class Box
{
    public void Open() { }
}

public class Failure : Exception
{
    public void Report() { }
}

public class App
{
    public void Run(IEnumerable<Box> boxes, object thing)
    {
        foreach (Box each in boxes)
        {
            each.Open();
//                ^ defined: 6
        }
        each.Open();
//           ^ defined:
        foreach (var item in boxes)
        {
            item.Open();
//                ^ defined:
        }
        using (Box scoped = new Box())
        {
            scoped.Open();
//                 ^ defined: 6
        }
        using var disposed = new Box();
        disposed.Open();
//               ^ defined: 6
        for (Box i = new Box(); i != null; i = null)
        {
            i.Open();
//            ^ defined: 6
        }
        try { }
        catch (Failure caught)
        {
            caught.Report();
//                 ^ defined: 11
        }
        if (thing is Box pattern)
        {
            pattern.Open();
//                  ^ defined: 6
        }
        switch (thing)
        {
            case Box matched:
                matched.Open();
//                      ^ defined: 6
                break;
        }
    }
}
