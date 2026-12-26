def emit_order_created(bus, order):
    bus.publish("order.created", {"order_id": order.id, "total": order.total})
