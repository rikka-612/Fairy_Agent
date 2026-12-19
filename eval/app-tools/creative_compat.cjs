// Run with node creative_compat.cjs. This is a contract test with stub
// documents, not a claim that the indicated Adobe releases have been installed.
const fs=require('node:fs'), path=require('node:path'),vm=require('node:vm');
const assert=require('node:assert/strict');
const root=path.resolve(__dirname,'../../app/src-tauri/src/computer');
const read=n=>fs.readFileSync(path.join(root,n+'.jsx'),'utf8');
const host=read('adobe_host');
let cases=0;
function simulate(ai,version,ops,options={}){
  const source=ai?'D:\\fixtures\\case.ai':'D:\\fixtures\\case.psd';
  const input={ai,source};
  if(ops)Object.assign(input,{work:source+'.working',steps:ops});
  const unit={as:()=>64};
  const doc={fullName:{fsName:options.switched?'another':source}, saved:!options.dirty,
    layers:[],width:unit,height:unit,resolution:72,mode:'RGB',artboards:[{name:'A',artboardRect:[0,0,64,-64]}],
    pageItems:[],pathItems:{add(){}},placedItems:[],textFrames:{add(){}},artLayers:{add(){}},resizeImage(){}};
  const app={version,activeDocument:doc,documents:[doc]};
  const ctx={app,params:input};
  const body=read(ai?'illustrator':'photoshop');
  const actual=JSON.parse(vm.runInNewContext('('+host+')(params,'+body+')',ctx,{timeout:800}));
  assert.equal(app.userInteractionLevel,undefined);
  assert.equal(app.displayDialogs,undefined);
  cases++;
  return actual;
}
for(const [ai,versions] of [[true,['26.0','27.8.1','31.0','99.4']],[false,['23.0','24.7','28.1','99.4']]]){
  for(const v of versions){
    const r=simulate(ai,v);
    assert.equal(r.v,v);
    assert.equal(r.caps.text,true);
    assert.equal(r.caps.png,false);
    assert.equal(r.caps.groups,false);
    assert.equal(simulate(ai,v,[{op:'group'}]).error,'groups unavailable');
    assert.match(simulate(ai,v,null,{dirty:true}).error,/save pending/);
    assert.match(simulate(ai,v,null,{switched:true}).error,/wrong active/);
    if(ai){
      assert.equal(r.caps.curves,true);
      assert.equal(r.caps.gradients,false);
      assert.equal(simulate(ai,v,[{op:'rect',gradient:['#112233','#223344']}]).error,'gradients unavailable');
      assert.equal(simulate(ai,v,[{op:'board'}]).error,'new artboards unavailable');
    } else {
      assert.equal(r.caps.resize,true);
      assert.equal(r.caps.canvas,false);
      assert.equal(simulate(ai,v,[{op:'canvas'}]).error,'image sizing unavailable');
    }
  }
}
console.log('Verified '+cases+' simulated interface and guard cases.');

// Live uses the same observed key for all mutations, including a save-only call.
{
  const doc={typename:'Document',name:'sample.ai',fullName:{name:'sample.ai',fsName:'D:/sample.ai',exists:true},
    path:{fsName:'D:/'},saved:false,layers:[],placedItems:[],pageItems:[],pathItems:{},textFrames:{},
    artboards:Object.assign([{name:'A',artboardRect:[0,0,100,-100]}],{getActiveArtboardIndex:()=>0})};
  const layer={name:'layer',typename:'Layer',visible:true,parent:doc};
  let saves=0;
  doc.save=()=>{saves++;doc.saved=true;};
  const shape=(uuid,curved)=>({
    uuid,name:'',typename:'PathItem',parent:layer,left:0,top:0,width:40,height:40,opacity:100,closed:true,
    pathPoints:[[0,0],[0,40],[40,40],[40,0]].map(anchor=>({anchor,leftDirection:anchor,rightDirection:curved?[10,20]:anchor})),
    remove(){doc.pageItems.splice(doc.pageItems.indexOf(this),1);doc.saved=false;}
  });
  const square=shape('1',false),circle=shape('2',true);
  doc.pageItems.push(square,circle);
  const app={version:'27',activeDocument:doc,documents:[doc]};
  const run=(params={})=>JSON.parse(vm.runInNewContext('('+host+')(params,'+read('illustrator')+')',
    {app,params:{ai:true,live:true,...params},UserInteractionLevel:{DONTDISPLAYALERTS:1}},{timeout:800}));
  const before=run();
  assert.equal(before.view.items[0].at(-1).corners.length,4);
  assert.equal(before.view.items[1].at(-1).curved,true);
  const steps=[{op:'delete',uuid:'1'}];
  square.locked=true;
  assert.match(run({key:before.key,steps,save:true}).error,/changed/);
  assert.match(run({key:run().key,steps,save:true}).error,/locked/);
  assert.equal(doc.pageItems.length,2);
  square.locked=false;
  const result=run({key:run().key,steps});
  assert.equal(result.saved,false);
  assert.deepEqual(doc.pageItems,[circle]);
  assert.equal(saves,0);
  assert.equal(run({key:run().key,steps:[],save:true}).saved,true);
  assert.equal(saves,1);
  doc.pageItems.push(...Array(320).fill(circle));
  doc.saved=false;
  const large=run();
  assert.equal(large.view.fileOnly,true);
  assert.match(run({key:large.key,steps:[{op:'delete',uuid:'2'}]}).error,/complex document/);
  assert.equal(run({key:large.key,steps:[],save:true}).saved,true);
  assert.equal(saves,2);
  assert.equal(doc.pageItems.length,321);
  doc.fullName.exists=false;
  assert.match(run({key:run().key,steps:[],save:true}).error,/Save As/);
  assert.equal(saves,2);
  assert.equal(app.userInteractionLevel,undefined);
  console.log('Verified Live object identity, stale and locked selections, draft and large-document save-only handling.');
}

// Output works on a fresh draft. Restore the active board even on failed export.
{
  const files=new Set();
  function File(path){this.fsName=path;this.exists=files.has(path);}
  let current=0;
  const boards=[0,1].map(i=>({name:String(i),artboardRect:[0,0,100,-100]}));
  boards.getActiveArtboardIndex=()=>current;
  boards.setActiveArtboardIndex=i=>{current=i;};
  const doc={name:'Draft',saved:false,artboards:boards,layers:[],pageItems:[],placedItems:[],pathItems:{},textFrames:{},
    saveAs(f){files.add(f.fsName);this.fullName=f;this.saved=true;},
    exportFile(f,type,options){
      assert.equal(current,1);
      assert.equal(options.horizontalScale,150);
      if(f.fsName.endsWith('bad.png'))throw new Error('export failed');
      files.add(f.fsName);
    }};
  const app={version:'27',activeDocument:doc,documents:[doc]};
  const run=params=>JSON.parse(vm.runInNewContext('('+host+')(params,'+read('illustrator')+')',
    {app,File,IllustratorSaveOptions:function(){},ExportOptionsPNG24:function(){},ExportType:{PNG24:1},
      params:{ai:true,live:true,...params},UserInteractionLevel:{DONTDISPLAYALERTS:1}},{timeout:800}));
  const output=(mode,path)=>run({steps:[],key:run({}).key,mode,output:path,board:2,scale:150});
  assert.equal(output('save_as','D:/poster.ai').published,true);
  assert.match(output('save_as','D:/poster.ai').error,/exists/);
  assert.equal(output('png','D:/poster.png').published,true);
  assert.equal(current,0);
  assert.match(output('png','D:/bad.png').error,/export failed/);
  assert.equal(current,0);
  assert.equal(doc.fullName.fsName,'D:/poster.ai');
  assert.equal(files.size,2);
  console.log('Verified draft Save As, collision refusal, PNG scale and active artboard restoration.');
}
