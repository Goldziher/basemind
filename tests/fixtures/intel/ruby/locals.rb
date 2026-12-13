def total(items, tax = 0.2, key:)
  sum = 0
  items.each do |item|
# ^ defined: 1
    sum += item * tax
  # ^ defined: 2
         # ^ defined: 3
                # ^ defined: 1
    scale = sum
  # ^ defined:
          # ^ defined: 2
  end
  sum = scale
# ^ defined: 2
      # ^ defined:
  [sum, key]
 # ^ defined: 2
      # ^ defined: 1
end
