#set document(title: [hex reference manual], date: none)
#set page(
  paper: "a4",
  fill: white,
  margin: (top: 20mm, bottom: 20mm, left: 18mm, right: 18mm),
  header: context [
    #if counter(page).get().first() > 1 [
      #set text(size: 7.5pt, fill: rgb("68747a"))
      #grid(columns: (1fr, auto), [hex reference manual], [$version$])
      #v(-4pt)
      #line(length: 100%, stroke: .3pt + rgb("d4dada"))
    ]
  ],
  footer: context [
    #set text(size: 8pt, fill: rgb("68747a"))
    #grid(columns: (1fr, auto), [hex · $version$], counter(page).display("1"))
  ],
)
#set text(font: "Ioskeley Mono", size: 8.8pt, fill: rgb("1f2427"), lang: "en")
#show raw: set text(font: "Ioskeley Mono", size: 8.1pt)
#show raw.where(block: false): box.with(
  fill: rgb("eef2f2"),
  inset: (x: 2.5pt, y: 0pt),
  outset: (y: 1.8pt),
  radius: 1.5pt,
)
#set par(leading: .68em, spacing: .78em)
#set heading(numbering: "1.1")
#show heading: set block(sticky: true)
#show figure: set block(breakable: true)
#show figure.where(kind: image): set block(breakable: false, sticky: true, above: 10pt, below: 10pt)
#set figure(supplement: [fig.], gap: 6pt)
#show figure.caption: set text(size: 8pt, fill: rgb("385462"))
#show figure.caption: set align(left)
#show figure.caption: it => block(inset: (left: 7pt), stroke: (left: 1.5pt + rgb("6f929a")), it)
#set table(
  align: left + top,
  stroke: .4pt + rgb("d4dada"),
  inset: (x: 6pt, y: 5pt),
  fill: (_, y) => if y == 0 { rgb("eef2f2") } else if calc.even(y) { rgb("f7f9f9") } else { white },
)
#set table.cell(breakable: false)
#show table: set align(left)
#show table: set text(size: 8pt)
#show table.cell.where(y: 0): set text(weight: "bold", fill: rgb("224452"))
#show link: set text(fill: rgb("22596e"))
#show heading.where(level: 1): it => [
  #if it.numbering != none { pagebreak(weak: true) }
  #v(4pt)
  #set text(size: 16.5pt, weight: "bold", fill: rgb("224452"))
  #it
  #v(4pt)
  #line(length: 100%, stroke: .6pt + rgb("c8cece"))
  #v(6pt)
]
#show heading.where(level: 2): it => [
  #v(8pt)
  #set text(size: 11.5pt, weight: "bold", fill: rgb("263238"))
  #it
  #v(2pt)
]
#show heading.where(level: 3): it => [
  #v(5pt)
  #set text(size: 9.5pt, weight: "bold", fill: rgb("394850"))
  #it
]
#show quote: it => [
  #block(
    width: 100%,
    breakable: true,
    inset: (left: 10pt, right: 10pt, top: 7pt, bottom: 7pt),
    fill: rgb("fdf6e9"),
    stroke: (left: 2.5pt + rgb("c27d28")),
    it.body,
  )
]

#v(6pt)
#text(size: 26pt, weight: "bold", fill: rgb("224452"))[hex reference manual]
#parbreak()
#text(size: 10pt, fill: rgb("58727a"))[$subtitle$]
#v(10pt)
#line(length: 100%, stroke: 1pt + rgb("2d353a"))
#v(8pt)
#let contents() = {
  pagebreak()
  text(size: 16pt, weight: "bold", fill: rgb("224452"))[contents]
  v(8pt)
  outline(title: none, depth: 2, indent: auto)
  pagebreak()
}
$body$
