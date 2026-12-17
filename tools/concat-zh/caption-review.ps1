param([string]$Path,[string]$TestMode='')
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$rows=@(Get-Content -LiteralPath $Path -Encoding UTF8 -Raw | ConvertFrom-Json | ForEach-Object {$_})
if(!$rows.Count){return}
$form=New-Object Windows.Forms.Form
$form.Text='Concat Personal · 字幕纠错'
$form.Size=New-Object Drawing.Size(940,520)
$form.MinimumSize=New-Object Drawing.Size(680,360)
$form.StartPosition='CenterScreen'
$form.Font=New-Object Drawing.Font('Microsoft YaHei UI',10)
$form.AutoScaleMode='Dpi'
$header=New-Object Windows.Forms.Label
$header.Dock='Top'
$header.Height=62
$header.TextAlign='MiddleLeft'
$header.Text="   发现 $($rows.Count) 处疑似错误    双击可编辑建议词。一键应用全部会采用所有有效建议，无需勾选。"
$grid=New-Object Windows.Forms.DataGridView
$grid.Dock='Fill'
$grid.RowHeadersVisible=$false
$grid.AllowUserToAddRows=$false
$grid.AllowUserToDeleteRows=$false
$grid.AllowUserToResizeRows=$false
$grid.BackgroundColor=[Drawing.Color]::White
$grid.RowTemplate.Height=38
$grid.ColumnHeadersHeight=34
$grid.AutoSizeColumnsMode='Fill'
$grid.SelectionMode='CellSelect'
$grid.AlternatingRowsDefaultCellStyle.BackColor=[Drawing.Color]::AliceBlue
$box=New-Object Windows.Forms.DataGridViewCheckBoxColumn
$box.HeaderText='采用'
$box.FillWeight=55
[void]$grid.Columns.Add($box)
foreach($item in @(@('时间',65),@('原文',105),@('建议词',125),@('提示',110),@('上下文',350))){
 $col=New-Object Windows.Forms.DataGridViewTextBoxColumn
 $col.HeaderText=$item[0]
 $col.FillWeight=$item[1]
 $col.ReadOnly=$item[0] -ne '建议词'
 $col.SortMode='NotSortable'
 [void]$grid.Columns.Add($col)
}
foreach($r in $rows){[void]$grid.Rows.Add([object[]]@($false,$r.time,$r.old,$r.new,$r.why,$r.context))}
$bottom=New-Object Windows.Forms.FlowLayoutPanel
$bottom.Dock='Bottom'
$bottom.Height=58
$bottom.FlowDirection='RightToLeft'
$bottom.Padding=New-Object Windows.Forms.Padding(8)
$allButton=New-Object Windows.Forms.Button
$apply=New-Object Windows.Forms.Button
$skip=New-Object Windows.Forms.Button
foreach($button in @($allButton,$apply,$skip)){
 $button.Size=New-Object Drawing.Size(150,34)
 $bottom.Controls.Add($button)
}
$allButton.Text='一键应用全部'
$allButton.BackColor=[Drawing.Color]::FromArgb(20,92,170)
$allButton.ForeColor=[Drawing.Color]::White
$allButton.FlatStyle='Flat'
$apply.Text='应用选中并继续'
$skip.Text='全部跳过'
$skip.Add_Click({$form.Close()})
$form.CancelButton=$skip
$saveChanges={ param($sender,$eventArgs)
 $grid.EndEdit() | Out-Null
 $changes=@{}
 foreach($row in $grid.Rows){
  if($sender -eq $allButton -or $row.Cells[0].Value -eq $true){
   $new=([string]$row.Cells[3].Value).Trim()
   if($new -and $new -ne $row.Cells[2].Value){$changes[[string]$row.Index]=$new}
  }
 }
 $changes | ConvertTo-Json -Compress | Set-Content -LiteralPath ([IO.Path]::ChangeExtension($Path,'out')) -Encoding UTF8
 $form.Close()
}
$apply.Add_Click($saveChanges)
$allButton.Add_Click($saveChanges)
$form.Controls.AddRange([Windows.Forms.Control[]]@($grid,$header,$bottom))
$form.Add_Shown({
 $form.Activate()
 if($TestMode){
  if($TestMode -eq 'apply'){
   $grid.Rows[0].Cells[0].Value=$true
   $grid.Rows[0].Cells[3].Value='志愿者'
   $apply.PerformClick()
  }elseif($TestMode -eq 'all'){
   $form.Size=$form.MinimumSize
   $grid.CurrentCell=$grid.Rows[0].Cells[3]
   [void]$grid.BeginEdit($true)
   $grid.EditingControl.Text='手动修改'
   $allButton.PerformClick()
  }else{$skip.PerformClick()}
 }
})
if($TestMode){$form.Opacity=0;$form.ShowInTaskbar=$false}
[void]$form.ShowDialog()
$form.Dispose()
