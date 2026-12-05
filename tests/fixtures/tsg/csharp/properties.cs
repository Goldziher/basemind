public class Person
{
    public string Name { get; set; }
    public int Age { get; private set; }

    public string Describe()
    {
        return Name;
//              ^ defined: 3
    }

    public void Birthday()
    {
        Age = Age + 1;
//       ^ defined: 4
//             ^ defined: 4
        this.Age = 0;
//            ^ defined: 4
    }
}
