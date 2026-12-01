import rectilis

layout = rectilis.Index("soc-64m.oas")
top = layout.top_cell()
window = (448300, 9940340, 454740, 9943060)  # one row of standard cells, in nm

diff = layout.merged(top, 1, 0, region=window)
poly = layout.merged(top, 2, 0, region=window)
contact = layout.merged(top, 3, 0, region=window)

gate = poly.intersected(diff)                      # a transistor wherever poly crosses diffusion
source_drain = diff.without(poly)                  # what is left of the diffusion
floating = source_drain.not_interacting(contact)   # pieces of it no contact lands on

for name, region in [("gate", gate), ("source_drain", source_drain), ("floating", floating)]:
    print(name, len(region.components()), "pieces,", region.area, "nm2")
