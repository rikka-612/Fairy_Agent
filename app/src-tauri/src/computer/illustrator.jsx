// Coordinates in points, relative to the requested artboard's top left.
function(d,h){
    var require=h.need,one=h.one,can=h.method,attempt=h.attempt;
    var boards=d.artboards,items=d.pageItems,layers=d.layers;
    var caps={artboards:can(boards,"add"),roundRect:can(d.pathItems,"roundedRectangle"),
        curves:can(d.pathItems,"add"),text:can(d.textFrames,"add"),
        groups:can(d.groupItems,"add"),gradients:can(d.gradients,"add"),
        png:typeof ExportOptionsPNG24!=="undefined"&&can(d,"exportFile")};
    function writable(o){
        for(var v=o;v&&v.typename!=="Document";v=v.parent)
            require(!v.locked&&!v.hidden&&(v.typename!=="Layer"||v.visible),"locked or hidden artwork");
        return o;
    }
    function board(n){n=n||1;require(n<=boards.length&&n>=1,"unknown board");return boards[n-1];}
    function pt(n,x,y){
        var r=board(n).artboardRect;
        return [r[0]+x,r[1]-y];
    }
    function colour(hex){
        var a=h.rgb(hex),c;
        if(d.documentColorSpace===DocumentColorSpace.CMYK){
            c=new CMYKColor();
            var k=Math.max(a[0],a[1],a[2]);
            c.black=(1-k/255)*100;c.cyan=k?(1-a[0]/k)*100:0;
            c.magenta=k?(1-a[1]/k)*100:0;c.yellow=k?(1-a[2]/k)*100:0;
        }else{
            c=new RGBColor();c.red=a[0];c.green=a[1];c.blue=a[2];
        }
        return c;
    }
    function ink(c){
        if(!c)return null;
        if(c.typename==="RGBColor"){
            var x=function(n){return ("0"+Math.round(n).toString(16)).slice(-2);};
            return "#"+x(c.red)+x(c.green)+x(c.blue);
        }
        if(c.typename==="CMYKColor")return [c.cyan,c.magenta,c.yellow,c.black];
        if(c.typename==="GradientColor")return "gradient:"+c.gradient.name;
        return c.typename;
    }
    function idOf(it){
        return attempt(function(){return it.uuid?String(it.uuid):null;},null);
    }
    function describe(it){
        var data={uuid:idOf(it)},p,j,a,pts=[];
        if(it.selected)data.selected=true;
        if(it.typename==="PathItem"&&it.closed&&it.pathPoints.length===4){
            for(j=0;j<4;j++){
                p=it.pathPoints[j];a=p.anchor;
                if(String(a)!==String(p.leftDirection)||String(a)!==String(p.rightDirection)){
                    data.curved=true;return data;
                }
                pts.push(a);
            }
            data.corners=pts;
        }
        return data;
    }
    function summary(verify){
        var b=[],l=[],a=[],j,r,it,f,t,s,x;
        for(j=0;j<Math.min(boards.length,verify?256:24);j++){
            r=boards[j].artboardRect;
            b.push([boards[j].name,r[2]-r[0],r[1]-r[3]]);
        }
        for(j=0;j<Math.min(layers.length,verify?256:30);j++){
            it=layers[j];l.push([it.name,it.visible,it.locked,it.pageItems.length]);
        }
        r=boards[0].artboardRect;
        for(j=0;j<Math.min(items.length,verify?1000:(h.live?320:64));j++){
            if(h.live&&!verify&&j>=64&&!items[j].selected)continue;
            it=items[j];t=it.typename;
            x=[it.name,t,it.parent.name,Math.round(it.opacity)];
            if(!verify){
                x.push([it.left-r[0],r[1]-it.top,it.width,it.height]);
                if(it.locked||it.hidden)x.push("protected");
            }
            if(t==="TextFrame"){
                s=it.contents;x.push(verify?s:s.slice(0,96));
                if(s.length){
                    f=it.textRange.characterAttributes;
                    x.push(attempt(function(){return [f.size,f.textFont.name,ink(f.fillColor)];},null));
                }
            }else if(t==="PathItem"){
                x.push([it.pathPoints.length,it.closed,it.filled?ink(it.fillColor):null,it.stroked?ink(it.strokeColor):null,it.stroked?it.strokeWidth:0]);
            }else if(t==="GroupItem")x.push(it.clipped);
            if(h.live&&!verify)x.push(describe(it));
            if(h.live&&!verify&&it.selected)a.unshift(x);
            else a.push(x);
        }
        return {boards:b,layers:l,items:a,counts:[boards.length,layers.length,items.length]};
    }
    function layer(o){
        return writable(o.layer?one(layers,o.layer):d.activeLayer);
    }
    function renameNew(it,name){it.name=name;require(it.name===name,"name rejected");return it;}
    // Some builds defer exposing newly created objects in pageItems until
    // redraw. Reindex once per dependent batch, not once per primitive.
    var pending=[];
    function sync(){
        if(!pending.length)return;
        if(can(app,"redraw"))app.redraw();
        items=d.pageItems;
        for(var i=0;i<pending.length;i++)one(items,pending[i]);
        pending=[];
    }
    function free(name){
        for(var j=0;j<pending.length;j++)require(pending[j]!==name,"duplicate object name");
        require(!one(items,name,true),"duplicate object name: "+name);
        pending.push(name);
    }
    function style(it,o){
        var isText=it.typename==="TextFrame",z;
        if(o.opacity!==undefined)it.opacity=o.opacity;
        if(isText){
            if(o.text!==undefined)it.contents=o.text.replace(/\r?\n/g,"\r");
            z=it.textRange.characterAttributes;
            if(o.font)z.textFont=app.textFonts.getByName(o.font);
            if(o.size)z.size=o.size;
            if(o.tracking!==undefined)z.tracking=o.tracking;
            if(o.fill)z.fillColor=colour(o.fill);
            if(o.align){
                var map={left:Justification.LEFT,center:Justification.CENTER,right:Justification.RIGHT};
                it.textRange.paragraphAttributes.justification=map[o.align];
            }
        }else{
            require(o.text===undefined&&!o.font&&!o.size&&o.tracking===undefined&&!o.align,"expected text");
            if(o.fill||o.stroke||o.gradient||o.weight||o.dash){
                require(it.typename==="PathItem","select a path to paint");
                if(o.fill){it.filled=o.fill!=="none";if(it.filled)it.fillColor=colour(o.fill);}
                if(o.stroke){it.stroked=o.stroke!=="none";if(it.stroked)it.strokeColor=colour(o.stroke);}
                if(o.weight){require(it.stroked,"no visible stroke");it.strokeWidth=o.weight;}
                if(o.dash){require(it.stroked,"no visible stroke");it.strokeDashes=o.dash;}
                if(o.gradient){
                    require(caps.gradients,"gradients unavailable");
                    var g=d.gradients.add(),v=new GradientColor();
                    g.name=it.name+" - gradient";
                    g.type=o.radial?GradientType.RADIAL:GradientType.LINEAR;
                    g.gradientStops[0].color=colour(o.gradient[0]);g.gradientStops[1].color=colour(o.gradient[1]);
                    v.gradient=g;it.filled=true;it.fillColor=v;
                }
            }
        }
    }
    function shape(o,parent){
        var collection=parent.pathItems,it,q,points=[],j,r;
        if(o.op==="path"){
            it=collection.add();
            for(j=0;j<o.points.length;j++){
                q=o.points[j];points.push(pt(o.board,q[0],q[1]));
            }
            it.setEntirePath(points);it.closed=!!o.closed;
            for(j=0;j<o.points.length;j++){
                q=o.points[j];
                if(q.length===6){
                    it.pathPoints[j].leftDirection=pt(o.board,q[2],q[3]);
                    it.pathPoints[j].rightDirection=pt(o.board,q[4],q[5]);
                }
            }
        }else{
            q=pt(o.board,o.x,o.y);
            if(o.op==="ellipse")it=collection.ellipse(q[1],q[0],o.w,o.h);
            else if(o.op==="polygon"||o.op==="star"){
                points=[];var isStar=o.op==="star",count=o.sides*(isStar?2:1);
                for(j=0;j<count;j++){
                    var angle=j*2*Math.PI/count-Math.PI/2,ratio=(isStar&&j%2)?(o.inner||0.5):1;
                    points.push([q[0]+o.w*(1+ratio*Math.cos(angle))/2,q[1]-o.h*(1+ratio*Math.sin(angle))/2]);
                }
                it=collection.add();it.setEntirePath(points);it.closed=true;
            }else if(o.radius){
                require(caps.roundRect&&o.radius<=Math.min(o.w,o.h)/2,"corner radius unavailable or too large");
                it=collection.roundedRectangle(q[1],q[0],o.w,o.h,o.radius,o.radius);
            }else it=collection.rectangle(q[1],q[0],o.w,o.h);
        }
        it.filled=false;it.stroked=false;
        return it;
    }
    function transform(it,o){
        if(o.w){it.width=o.w;it.height=o.h;}
        if(o.scale)it.resize(o.scale,o.scale);
        if(o.rotate)it.rotate(o.rotate);
        if(o.dx||o.dy)it.translate(o.dx||0,-(o.dy||0));
        if(o.x!==undefined)it.position=pt(o.board,o.x,o.y);
        if(o.z)it.zOrder(o.z==="front"?ZOrderMethod.BRINGTOFRONT:ZOrderMethod.SENDTOBACK);
    }
    function byId(id){
        var hit=null;
        require(h.live&&id,"live object ID required");
        for(var j=0;j<items.length;j++){
            if(j>=64&&!items[j].selected)continue;
            if(idOf(items[j])===id){
                require(!hit,"ambiguous object ID");
                hit=items[j];
            }
        }
        require(hit,"object not in snapshot");
        return writable(hit);
    }
    function members(o){
        var r=[],j,k,p;
        if(!o.ids){
            for(j=0;j<o.members.length;j++)r.push(writable(one(items,o.members[j])));
            return r;
        }
        for(j=0;j<o.ids.length;j++)r.push(byId(o.ids[j]));
        for(j=0;j<r.length;j++){
            require(!r[j].clipping&&!r[j].guides&&r[j].parent.typename!=="CompoundPathItem","protected path");
            for(p=r[j].parent;p&&p.typename!=="Document";p=p.parent)
                for(k=0;k<r.length;k++)require(p!==r[k],"cannot target both a group and its contents");
        }
        return r;
    }
    function apply(o){
        var it,q,j,g,z,ref,v;
        if(o.members||o.ids||o.uuid||o.op==="edit"||o.op==="duplicate")sync();
        if(o.uuid)it=byId(o.uuid);
        switch(o.op){
        case "board":
            require(caps.artboards&&!one(boards,o.name,true),"unsupported or duplicate artboard");
            q=pt(1,o.x,o.y);renameNew(boards.add([q[0],q[1],q[0]+o.w,q[1]-o.h]),o.name);break;
        case "board_edit":
            it=board(o.board);q=it.artboardRect;
            if(o.w)it.artboardRect=[q[0],q[1],q[0]+o.w,q[1]-o.h];
            if(o.name)renameNew(it,o.name);break;
        case "layer":
            require(!one(layers,o.name,true),"duplicate layer");
            renameNew(layers.add(),o.name);break;
        case "layer_edit":
            it=writable(one(layers,o.name));
            if(o.rename){require(!one(layers,o.rename,true),"duplicate layer");renameNew(it,o.rename);}
            if(o.opacity!==undefined)it.opacity=o.opacity;
            if(o.visible!==undefined)it.visible=o.visible;break;
        case "text":
            free(o.name);require(caps.text,"text unavailable");
            it=renameNew(layer(o).textFrames.add(),o.name);
            style(it,o);it.position=pt(o.board,o.x,o.y);break;
        case "rect":case "ellipse":case "polygon":case "star":case "path":
            free(o.name);it=renameNew(shape(o,layer(o)),o.name);
            style(it,o);require(it.filled||it.stroked,"missing fill or stroke");break;
        case "active_board":
            board(o.board);boards.setActiveArtboardIndex(o.board-1);break;
        case "select_ids":
            v=members(o);d.selection=null;
            for(j=0;j<v.length;j++)v[j].selected=true;
            break;
        case "center_on_board":
            q=board(o.board||boards.getActiveArtboardIndex()+1).artboardRect;
            ref=it.geometricBounds;
            it.translate((q[0]+q[2]-ref[0]-ref[2])/2,(q[1]+q[3]-ref[1]-ref[3])/2);break;
        case "outline_text":
            require(it.typename==="TextFrame"&&it.contents.length,"expected nonempty text");
            it.createOutline();items=d.pageItems;break;
        case "flip_horizontal":case "flip_vertical":
            it.resize(o.op==="flip_horizontal"?-100:100,o.op==="flip_vertical"?-100:100,true,true,true,true,100,Transformation.CENTER);break;
        case "space_x":case "space_y":
            v=members(o);
            var horiz=o.op==="space_x";
            v.sort(function(a,b){return horiz?a.left-b.left:b.top-a.top;});
            for(j=1;j<v.length;j++){
                ref=v[j-1].geometricBounds;q=v[j].geometricBounds;
                if(horiz)v[j].translate(ref[2]+o.gap-q[0],0);
                else v[j].translate(0,ref[3]-o.gap-q[1]);
            }
            break;
        case "deselect":
            d.selection=null;break;
        case "select":
            d.selection=null;it.selected=true;break;
        case "ungroup":
            require(it.typename==="GroupItem"&&!it.clipped,"expected an unclipped group");
            v=[];
            for(j=0;j<it.pageItems.length;j++)v.push(writable(it.pageItems[j]));
            for(j=0;j<v.length;j++)v[j].move(it,ElementPlacement.PLACEBEFORE);
            require(!it.pageItems.length,"group not empty");
            it.remove();items=d.pageItems;break;
        case "delete":
            require(!it.clipping&&!it.guides&&it.parent.typename!=="CompoundPathItem","protected path");
            it.remove();items=d.pageItems;
            break;
        case "edit":case "edit_id":
            if(!o.uuid)it=writable(one(items,o.name));
            if(o.rename){free(o.rename);renameNew(it,o.rename);}
            if(o.layer)it.move(layer(o),ElementPlacement.PLACEATBEGINNING);
            style(it,o);transform(it,o);break;
        case "duplicate":case "duplicate_id":
            free(o.name);it=renameNew((it||writable(one(items,o.source))).duplicate(),o.name);
            if(o.layer)it.move(layer(o),ElementPlacement.PLACEATBEGINNING);
            style(it,o);transform(it,o);break;
        case "group":case "clip":case "group_ids":case "clip_ids":
            free(o.name);require(caps.groups,"grouping unavailable");v=members(o);
            if(o.op==="clip"||o.op==="clip_ids")require(v[0].typename==="PathItem"&&v[0].closed,"first member must be a closed mask");
            g=renameNew(layer(o).groupItems.add(),o.name);
            for(j=v.length-1;j>=0;j--)v[j].move(g,ElementPlacement.PLACEATBEGINNING);
            if(o.op==="clip"||o.op==="clip_ids"){v[0].clipping=true;g.clipped=true;}
            if(o.opacity!==undefined)g.opacity=o.opacity;
            break;
        case "layout":case "grid_ids":
            v=members(o);ref=pt(o.board,o.x,o.y);
            var cols=o.columns||v.length,top=ref[1],left=ref[0],tall=0;
            for(j=0;j<v.length;j++){
                if(j&&!(j%cols)){left=ref[0];top-=tall+(o.gapY||0);tall=0;}
                v[j].position=[left,top];left+=v[j].width+(o.gap||0);tall=Math.max(tall,v[j].height);
            }break;
        case "align":case "align_ids":
            v=members(o);ref=v[0].geometricBounds;
            for(j=1;j<v.length;j++){
                it=v[j];q=it.geometricBounds;z={left:0,top:1,right:2,bottom:3}[o.edge];
                if(o.edge==="centerX")it.translate((ref[0]+ref[2]-q[0]-q[2])/2,0);
                else if(o.edge==="centerY")it.translate(0,(ref[1]+ref[3]-q[1]-q[3])/2);
                else if(z===0||z===2)it.translate(ref[z]-q[z],0);
                else it.translate(0,ref[z]-q[z]);
            }break;
        default:require(false,"unknown operation");
        }
    }
    function limit(){
        sync();
        require(items.length<=320&&boards.length<=32&&layers.length<=64,"complex document");
        require(h.live||!d.placedItems||!d.placedItems.length,"linked artwork not supported in a copy");
    }
    return {caps:caps,limit:limit,snapshot:function(){var s=summary(false);if(h.live)s.activeBoard=boards.getActiveArtboardIndex()+1;return s;},verify:function(){return h.pack(summary(true));},apply:apply,
        png:function(path,n,scale){
            require(caps.png,"PNG unavailable");var r=board(n).artboardRect;
            require((r[2]-r[0])*(r[1]-r[3])*scale*scale<=120000000000,"large export");
            if(can(boards,"setActiveArtboardIndex"))boards.setActiveArtboardIndex(n-1);
            else require(boards.length===1,"cannot select artboard");
            var opts=new ExportOptionsPNG24();
            opts.antiAliasing=true;opts.transparency=true;opts.artBoardClipping=true;
            opts.horizontalScale=opts.verticalScale=scale;
            d.exportFile(new File(path),ExportType.PNG24,opts);
        }
    };
}
