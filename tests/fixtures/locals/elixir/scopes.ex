defmodule Demo.Math do
  alias Demo.Helpers, as: Help
  def add(left, right) do
    sum = left + right
#         ^ defined: 3
#                ^ defined: 3
    sum * factor(sum)
#   ^ defined: 4
#         ^ defined: 11
  end
  defp factor(value), do: value * 2
#                         ^ defined: 11
  def split([head | tail], %{limit: cap} = options) when is_integer(cap) do
    {first, second} = {head, tail}
#                      ^ defined: 13
#                            ^ defined: 13
    [first, second, cap, options]
#    ^ defined: 14
#           ^ defined: 14
#                   ^ defined: 13
#                        ^ defined: 13
  end
  def run(input) do
    case input do
      {:ok, value} -> value + 1
#                     ^ defined: 25
      other -> other
#              ^ defined: 27
    end
    total = fn left, right -> left + right + input end
#                             ^ defined: 30
#                                    ^ defined: 30
#                                            ^ defined: 23
    total.(1, 2)
#   ^ defined: 30
    for item <- input, do: item
#                          ^ defined: 36
    with {:ok, found} <- lookup(input) do
#                               ^ defined: 23
      found
#     ^ defined: 38
    end
    add(1, 2)
#   ^ defined: 3
    Help.call(input)
#   ^ defined: 2
  end
  def later do
    first = second
#           ^ defined: 51
    second = 2
    ^second = first
#    ^ defined: 51
#             ^ defined: 49
  end
end
