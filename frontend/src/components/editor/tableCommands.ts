import type { Editor } from '@tiptap/core'
import type { Node as PMNode, ResolvedPos } from '@tiptap/pm/model'
import { TextSelection } from '@tiptap/pm/state'

interface TableContext {
  table: PMNode
  tablePos: number
  rowIndex: number
  colIndex: number
  rowCount: number
  colCount: number
}

function findTableContext($pos: ResolvedPos): TableContext | null {
  let tableDepth = -1
  let rowDepth = -1
  let cellDepth = -1

  for (let d = $pos.depth; d > 0; d--) {
    const name = $pos.node(d).type.name
    if (cellDepth === -1 && (name === 'tableCell' || name === 'tableHeader')) {
      cellDepth = d
    } else if (rowDepth === -1 && name === 'tableRow') {
      rowDepth = d
    } else if (name === 'table') {
      tableDepth = d
      break
    }
  }

  if (tableDepth === -1 || rowDepth === -1 || cellDepth === -1) return null

  const table = $pos.node(tableDepth)
  const tablePos = $pos.before(tableDepth)
  const rowIndex = $pos.index(tableDepth)
  const colIndex = $pos.index(rowDepth)
  const rowCount = table.childCount
  const colCount = table.child(rowIndex).childCount

  return { table, tablePos, rowIndex, colIndex, rowCount, colCount }
}

export function isInTable(editor: Editor | null | undefined): boolean {
  if (!editor) return false
  return findTableContext(editor.state.selection.$from) !== null
}

export function insertTable(editor: Editor, rows = 3, cols = 3): boolean {
  const { schema } = editor.state
  const tableType = schema.nodes.table
  const rowType = schema.nodes.tableRow
  const headerType = schema.nodes.tableHeader
  const cellType = schema.nodes.tableCell
  const paragraphType = schema.nodes.paragraph
  if (!tableType || !rowType || !headerType || !cellType || !paragraphType) return false

  const tableRows: PMNode[] = []
  for (let r = 0; r < rows; r++) {
    const cells: PMNode[] = []
    for (let c = 0; c < cols; c++) {
      const type = r === 0 ? headerType : cellType
      cells.push(type.create(null, paragraphType.create()))
    }
    tableRows.push(rowType.create(null, cells))
  }

  const tableNode = tableType.create(null, tableRows)
  return editor.chain().focus().insertContent(tableNode.toJSON()).run()
}

export function addTableRow(editor: Editor, offset: 0 | 1): boolean {
  const { state, view } = editor
  const ctx = findTableContext(state.selection.$from)
  if (!ctx) return false
  const { schema } = state
  const rowType = schema.nodes.tableRow
  const cellType = schema.nodes.tableCell
  const paragraphType = schema.nodes.paragraph
  if (!rowType || !cellType || !paragraphType) return false

  const newCells: PMNode[] = []
  for (let c = 0; c < ctx.colCount; c++) {
    newCells.push(cellType.create(null, paragraphType.create()))
  }
  const newRow = rowType.create(null, newCells)

  const insertIdx = ctx.rowIndex + offset
  let insertPos = ctx.tablePos + 1
  for (let r = 0; r < insertIdx; r++) {
    insertPos += ctx.table.child(r).nodeSize
  }

  const tr = state.tr.insert(insertPos, newRow)
  tr.setSelection(TextSelection.near(tr.doc.resolve(insertPos + 2)))
  view.dispatch(tr.scrollIntoView())
  view.focus()
  return true
}

export function deleteTableRow(editor: Editor): boolean {
  const { state, view } = editor
  const ctx = findTableContext(state.selection.$from)
  if (!ctx) return false

  if (ctx.rowCount <= 1) {
    return deleteTable(editor)
  }

  let rowPos = ctx.tablePos + 1
  for (let r = 0; r < ctx.rowIndex; r++) {
    rowPos += ctx.table.child(r).nodeSize
  }
  const rowSize = ctx.table.child(ctx.rowIndex).nodeSize
  const tr = state.tr.delete(rowPos, rowPos + rowSize)
  const safePos = Math.min(rowPos + 2, tr.doc.content.size - 1)
  tr.setSelection(TextSelection.near(tr.doc.resolve(Math.max(1, safePos))))
  view.dispatch(tr.scrollIntoView())
  view.focus()
  return true
}

export function addTableColumn(editor: Editor, offset: 0 | 1): boolean {
  const { state, view } = editor
  const ctx = findTableContext(state.selection.$from)
  if (!ctx) return false
  const { schema } = state
  const headerType = schema.nodes.tableHeader
  const cellType = schema.nodes.tableCell
  const paragraphType = schema.nodes.paragraph
  if (!headerType || !cellType || !paragraphType) return false

  const targetCol = ctx.colIndex + offset
  const rows: PMNode[] = []
  for (let r = 0; r < ctx.rowCount; r++) {
    const row = ctx.table.child(r)
    const isHeaderRow = row.childCount > 0 && row.child(0).type.name === 'tableHeader'
    const newCell = (isHeaderRow ? headerType : cellType).create(null, paragraphType.create())
    const cells: PMNode[] = []
    for (let c = 0; c <= row.childCount; c++) {
      if (c === targetCol) cells.push(newCell)
      if (c < row.childCount) cells.push(row.child(c))
    }
    rows.push(row.type.create(row.attrs, cells))
  }

  const nextTable = ctx.table.type.create(ctx.table.attrs, rows)
  const tr = state.tr.replaceWith(ctx.tablePos, ctx.tablePos + ctx.table.nodeSize, nextTable)
  view.dispatch(tr.scrollIntoView())
  view.focus()
  return true
}

export function deleteTableColumn(editor: Editor): boolean {
  const { state, view } = editor
  const ctx = findTableContext(state.selection.$from)
  if (!ctx) return false

  if (ctx.colCount <= 1) {
    return deleteTable(editor)
  }

  const rows: PMNode[] = []
  for (let r = 0; r < ctx.rowCount; r++) {
    const row = ctx.table.child(r)
    const cells: PMNode[] = []
    for (let c = 0; c < row.childCount; c++) {
      if (c !== ctx.colIndex) cells.push(row.child(c))
    }
    if (cells.length > 0) {
      rows.push(row.type.create(row.attrs, cells))
    }
  }

  const nextTable = ctx.table.type.create(ctx.table.attrs, rows)
  const tr = state.tr.replaceWith(ctx.tablePos, ctx.tablePos + ctx.table.nodeSize, nextTable)
  view.dispatch(tr.scrollIntoView())
  view.focus()
  return true
}

export function toggleHeaderRow(editor: Editor): boolean {
  const { state, view } = editor
  const ctx = findTableContext(state.selection.$from)
  if (!ctx) return false
  const { schema } = state
  const headerType = schema.nodes.tableHeader
  const cellType = schema.nodes.tableCell
  if (!headerType || !cellType) return false

  const firstRow = ctx.table.child(0)
  const currentlyHeader = firstRow.childCount > 0 && firstRow.child(0).type.name === 'tableHeader'
  const nextType = currentlyHeader ? cellType : headerType
  const newFirstCells: PMNode[] = []
  for (let c = 0; c < firstRow.childCount; c++) {
    const cell = firstRow.child(c)
    newFirstCells.push(nextType.create(cell.attrs, cell.content))
  }
  const rows: PMNode[] = [firstRow.type.create(firstRow.attrs, newFirstCells)]
  for (let r = 1; r < ctx.rowCount; r++) {
    rows.push(ctx.table.child(r))
  }
  const nextTable = ctx.table.type.create(ctx.table.attrs, rows)
  const tr = state.tr.replaceWith(ctx.tablePos, ctx.tablePos + ctx.table.nodeSize, nextTable)
  view.dispatch(tr.scrollIntoView())
  view.focus()
  return true
}

export function deleteTable(editor: Editor): boolean {
  const { state, view } = editor
  const ctx = findTableContext(state.selection.$from)
  if (!ctx) return false
  const tr = state.tr.delete(ctx.tablePos, ctx.tablePos + ctx.table.nodeSize)
  view.dispatch(tr.scrollIntoView())
  view.focus()
  return true
}
