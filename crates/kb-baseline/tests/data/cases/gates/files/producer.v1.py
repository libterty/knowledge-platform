def emit_order_created(bus, order):
    bus.publish("order.created", {"orderId": order.id, "total": order.total})
