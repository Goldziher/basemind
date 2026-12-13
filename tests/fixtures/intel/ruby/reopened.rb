class Account
  def balance
    1
  end
end

class Account
    # ^ defined: 1
  def deposit(amount)
    balance + amount
  # ^ defined: 2
  end
end
